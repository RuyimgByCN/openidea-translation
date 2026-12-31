use crate::config::{
    EndpointAuth, EngineId, LEGACY_SECRET_DEEPL, LEGACY_SECRET_MICROSOFT, LEGACY_SECRET_OPENAI,
    SECRET_GROUP_DEEPL, SECRET_GROUP_MICROSOFT, SECRET_GROUP_OPENAI, TranslationConfig,
    resolve_endpoint_secret,
};
use crate::languages::{
    deepl_supports_formality, normalize_detected_code, to_alibaba_code, to_baidu_code,
    to_deepl_source, to_deepl_target, to_google_code, to_microsoft_code, to_openai_name,
    to_youdao_code,
};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use hmac::{Hmac, KeyInit, Mac};
use md5::Md5;
use openidea_plugin::{Error, HttpRequest, host};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha1::Sha1;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static NONCE_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Phonetics {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub us: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uk: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub general: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DictEntry {
    pub pos: String,
    pub terms: Vec<String>,
    #[serde(default)]
    pub explains: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExampleItem {
    pub source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranslationResult {
    pub engine: String,
    pub original_text: String,
    pub query_text: String,
    pub translation: String,
    pub source_lang: String,
    pub target_lang: String,
    #[serde(default)]
    pub phonetics: Phonetics,
    #[serde(default)]
    pub dict: Vec<DictEntry>,
    #[serde(default)]
    pub synonyms: Vec<String>,
    #[serde(default)]
    pub examples: Vec<ExampleItem>,
    #[serde(default)]
    pub alternatives: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spell_correction: Option<String>,
    pub from_cache: bool,
    pub latency_ms: u64,
}

pub fn unix_secs_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

pub fn unix_millis_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (y + if m <= 2 { 1 } else { 0 }, m as u32, d as u32)
}

pub fn format_utc_iso8601(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let h = rem / 3_600;
    let m = (rem % 3_600) / 60;
    let s = rem % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{h:02}:{m:02}:{s:02}Z")
}

pub fn next_nonce() -> String {
    let seq = NONCE_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("{}-{seq}", unix_millis_now())
}

/// Strict RFC 3986 percent-encoding (spaces encoded as `%20`, `A-Za-z0-9-_.~` unescaped).
pub fn percent_encode_rfc3986(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    for b in input.bytes() {
        let unreserved = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~');
        if unreserved {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(hex_upper(b >> 4));
            out.push(hex_upper(b & 0x0F));
        }
    }
    out
}

fn hex_upper(nibble: u8) -> char {
    match nibble {
        0..=9 => (b'0' + nibble) as char,
        _ => (b'A' + (nibble - 10)) as char,
    }
}

const SECRET_PLACEHOLDER_PREFIX: &str = "{{secret:";

/// Serializes a JSON value for an HTTP request body while escaping `{` inside
/// JSON string literals as `\u007b` so OpenIDEA's host-side `{{secret:...}}`
/// UTF-8 body expansion can never be triggered by untrusted text or prompts.
pub(crate) fn serialize_json_body_safe(value: &Value) -> Result<String, Error> {
    let raw = serde_json::to_string(value)
        .map_err(|e| Error::Failed(format!("JSON body serialize error: {e}")))?;
    let mut out = String::with_capacity(raw.len());
    let mut in_string = false;
    let mut escaped = false;
    for ch in raw.chars() {
        if in_string {
            if escaped {
                out.push(ch);
                escaped = false;
            } else {
                match ch {
                    '\\' => {
                        out.push(ch);
                        escaped = true;
                    }
                    '"' => {
                        out.push(ch);
                        in_string = false;
                    }
                    '{' => out.push_str("\\u007b"),
                    _ => out.push(ch),
                }
            }
        } else {
            if ch == '"' {
                in_string = true;
            }
            out.push(ch);
        }
    }
    ensure_body_has_no_secret_placeholder(&out)?;
    Ok(out)
}

pub(crate) fn ensure_body_has_no_secret_placeholder(body: &str) -> Result<(), Error> {
    if body.contains(SECRET_PLACEHOLDER_PREFIX) {
        return Err(Error::Invalid(
            "Refused to send request body containing reserved secret placeholder".into(),
        ));
    }
    Ok(())
}

fn sanitize_azure_region_header(region: &str) -> Option<String> {
    let trimmed = region.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("global") {
        return None;
    }
    let clean: String = trimmed
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .collect::<String>()
        .to_ascii_lowercase();
    if clean.is_empty() || clean == "global" {
        None
    } else {
        Some(clean)
    }
}

pub fn form_urlencode(pairs: &[(&str, &str)]) -> String {
    pairs
        .iter()
        .map(|(k, v)| format!("{}={}", percent_encode_rfc3986(k), percent_encode_rfc3986(v)))
        .collect::<Vec<_>>()
        .join("&")
}

/// Youdao v3 `input` truncation rule based on Unicode character count.
pub fn youdao_truncate(q: &str) -> String {
    let count = q.chars().count();
    if count <= 20 {
        return q.to_owned();
    }
    let head: String = q.chars().take(10).collect();
    let tail: String = q.chars().skip(count - 10).collect();
    format!("{head}{count}{tail}")
}

pub fn youdao_v3_sign(
    app_key: &str,
    q: &str,
    salt: &str,
    curtime: &str,
    app_secret: &str,
) -> String {
    let input = youdao_truncate(q);
    let raw = format!("{app_key}{input}{salt}{curtime}{app_secret}");
    hex::encode(Sha256::digest(raw.as_bytes()))
}

pub fn baidu_md5_sign(app_id: &str, q: &str, salt: &str, secret_key: &str) -> String {
    let raw = format!("{app_id}{q}{salt}{secret_key}");
    hex::encode(Md5::digest(raw.as_bytes()))
}

pub fn alibaba_rpc_sign(
    method: &str,
    params: &BTreeMap<String, String>,
    access_key_secret: &str,
) -> Result<String, Error> {
    let canonical_query = params
        .iter()
        .filter(|(k, _)| k.as_str() != "Signature")
        .map(|(k, v)| format!("{}={}", percent_encode_rfc3986(k), percent_encode_rfc3986(v)))
        .collect::<Vec<_>>()
        .join("&");
    let string_to_sign = format!(
        "{}&{}&{}",
        method.to_ascii_uppercase(),
        percent_encode_rfc3986("/"),
        percent_encode_rfc3986(&canonical_query)
    );
    let signing_key = format!("{access_key_secret}&");
    let mut mac = <Hmac<Sha1> as KeyInit>::new_from_slice(signing_key.as_bytes())
        .map_err(|e| Error::Failed(format!("Alibaba HMAC init error: {e}")))?;
    mac.update(string_to_sign.as_bytes());
    Ok(STANDARD.encode(mac.finalize().into_bytes()))
}

pub fn translate_with_engine(
    engine: EngineId,
    raw_text: &str,
    query_text: &str,
    source_lang: &str,
    target_lang: &str,
    cfg: &TranslationConfig,
) -> Result<TranslationResult, Error> {
    translate_with_engine_mode(
        engine,
        raw_text,
        query_text,
        source_lang,
        target_lang,
        cfg,
        false,
    )
}

pub fn translate_with_engine_mode(
    engine: EngineId,
    raw_text: &str,
    query_text: &str,
    source_lang: &str,
    target_lang: &str,
    cfg: &TranslationConfig,
    is_document: bool,
) -> Result<TranslationResult, Error> {
    translate_impl(engine, raw_text, query_text, source_lang, target_lang, cfg, is_document, true)
}

/// Hover translation must never stream into the regular Translation panel.
pub(crate) fn translate_hover_document(
    query_text: &str,
    source_lang: &str,
    target_lang: &str,
    cfg: &TranslationConfig,
) -> Result<TranslationResult, Error> {
    translate_impl(cfg.engine, query_text, query_text, source_lang, target_lang, cfg, true, false)
}

fn translate_impl(
    engine: EngineId, raw_text: &str, query_text: &str, source_lang: &str,
    target_lang: &str, cfg: &TranslationConfig, is_document: bool, allow_stream: bool,
) -> Result<TranslationResult, Error> {
    let start_ms = unix_millis_now();
    let mut res = match engine {
        EngineId::Google => translate_google(query_text, source_lang, target_lang, cfg)?,
        EngineId::Microsoft => translate_microsoft(query_text, source_lang, target_lang, cfg)?,
        EngineId::Openai => {
            translate_openai(query_text, source_lang, target_lang, cfg, is_document, allow_stream)?
        }
        EngineId::Deepl => translate_deepl(query_text, source_lang, target_lang, cfg)?,
        EngineId::Youdao => translate_youdao(query_text, source_lang, target_lang, cfg)?,
        EngineId::Baidu => translate_baidu(query_text, source_lang, target_lang, cfg)?,
        EngineId::Alibaba => translate_alibaba(query_text, source_lang, target_lang, cfg)?,
    };
    res.engine = engine.as_str().to_owned();
    res.original_text = raw_text.to_owned();
    res.query_text = query_text.to_owned();
    res.from_cache = false;
    res.latency_ms = unix_millis_now().saturating_sub(start_ms);
    Ok(res)
}

fn truncate_msg(s: &str, max: usize) -> String {
    let mut out: String = s.chars().take(max).collect();
    if s.chars().count() > max {
        out.push_str("...");
    }
    out
}

fn strip_tag_block(input: &str, tag: &str) -> String {
    let open_pat = format!("<{tag}");
    let close_pat = format!("</{tag}>");
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    loop {
        let lower = rest.to_ascii_lowercase();
        let Some(start) = lower.find(&open_pat) else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..start]);
        let after_open = &lower[start..];
        if let Some(end_rel) = after_open.find(&close_pat) {
            rest = &rest[start + end_rel + close_pat.len()..];
        } else {
            break;
        }
    }
    out
}

fn clean_error_body(body: &str) -> String {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let lower = trimmed.to_ascii_lowercase();
    let cleaned =
        if trimmed.starts_with('<') || lower.contains("<html") || lower.contains("<!doctype") {
            let no_style = strip_tag_block(trimmed, "style");
            let no_script = strip_tag_block(&no_style, "script");
            let mut plain = String::with_capacity(no_script.len());
            let mut in_tag = false;
            for ch in no_script.chars() {
                match ch {
                    '<' => {
                        in_tag = true;
                        plain.push(' ');
                    }
                    '>' => in_tag = false,
                    _ if !in_tag => plain.push(ch),
                    _ => {}
                }
            }
            plain
                .replace("&quot;", "\"")
                .replace("&amp;", "&")
                .replace("&lt;", "<")
                .replace("&gt;", ">")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        } else {
            trimmed.to_owned()
        };
    truncate_msg(&cleaned, 180)
}

fn check_http_status(status: u16, body: &str, engine: &str) -> Result<(), Error> {
    if (200..300).contains(&status) {
        return Ok(());
    }
    if status == 429 {
        return Err(Error::Failed(format!(
            "{engine} HTTP 429: Rate limited by upstream server. Retry later, switch engine (e.g. Microsoft Translator), or configure an API key."
        )));
    }
    let detail = clean_error_body(body);
    if detail.is_empty() {
        Err(Error::Failed(format!("{engine} HTTP {status}")))
    } else {
        Err(Error::Failed(format!("{engine} HTTP {status}: {detail}")))
    }
}

// ---------------------------------------------------------------------------
// 1. Google Translate (Free gtx + Cloud API v2)
// ---------------------------------------------------------------------------

fn translate_google(
    text: &str,
    source_lang: &str,
    target_lang: &str,
    cfg: &TranslationConfig,
) -> Result<TranslationResult, Error> {
    if cfg.google_mode == "cloud-api" {
        return translate_google_cloud(text, source_lang, target_lang, cfg);
    }

    let host = if cfg.google_custom_host.is_empty() {
        "translate.googleapis.com"
    } else {
        cfg.google_custom_host
            .trim_start_matches("https://")
            .trim_start_matches("http://")
            .trim_end_matches('/')
    };
    let sl = to_google_code(source_lang);
    let tl = to_google_code(target_lang);
    let hl = if cfg.is_zh() { "zh-CN" } else { "en" };

    let extra_dt = if cfg.google_use_spell_check {
        "&dt=at&dt=qca"
    } else {
        "&dt=at"
    };
    let url = format!(
        "https://{host}/translate_a/single?client=gtx&sl={}&tl={}&hl={}&dt=t&dt=bd&dt=md&dt=rm&dt=ss&dt=ex{extra_dt}&dj=1&q={}",
        percent_encode_rfc3986(sl),
        percent_encode_rfc3986(tl),
        percent_encode_rfc3986(hl),
        percent_encode_rfc3986(text)
    );
    let mut req = HttpRequest::get(&url).header("Accept", "application/json");
    req.timeout_ms = Some(15_000);
    let resp = host::fetch(&req)?;
    let body = resp.text();
    check_http_status(resp.status, &body, "Google Translate")?;

    let v: Value = serde_json::from_str(&body)
        .map_err(|e| Error::Failed(format!("Google response parse error: {e}")))?;

    let mut translated = String::new();
    let mut src_translit: Option<String> = None;
    let mut tgt_translit: Option<String> = None;
    if let Some(sentences) = v.get("sentences").and_then(Value::as_array) {
        for s in sentences {
            if let Some(t) = s.get("trans").and_then(Value::as_str) {
                translated.push_str(t);
            }
            if src_translit.is_none()
                && let Some(p) = s.get("src_translit").and_then(Value::as_str)
                && !p.trim().is_empty()
            {
                src_translit = Some(p.trim().to_owned());
            }
            if tgt_translit.is_none()
                && let Some(p) = s.get("translit").and_then(Value::as_str)
                && !p.trim().is_empty()
            {
                tgt_translit = Some(p.trim().to_owned());
            }
        }
    }
    if translated.trim().is_empty() {
        return Err(Error::Failed("Google returned an empty translation".into()));
    }

    let mut dict = Vec::new();
    let mut alternatives = Vec::new();
    if let Some(entries) = v.get("dict").and_then(Value::as_array) {
        for entry in entries {
            let pos = entry
                .get("pos")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_owned();
            let terms: Vec<String> = entry
                .get("terms")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(|s| s.trim().to_owned())
                        .filter(|s| !s.is_empty())
                        .collect()
                })
                .unwrap_or_default();
            for term in terms.iter().take(4) {
                if !alternatives.contains(term) && term != translated.trim() {
                    alternatives.push(term.clone());
                }
            }
            let mut explains = Vec::new();
            if let Some(detail_arr) = entry.get("entry").and_then(Value::as_array) {
                for item in detail_arr.iter().take(5) {
                    if let Some(word) = item.get("word").and_then(Value::as_str) {
                        let rev: Vec<&str> = item
                            .get("reverse_translation")
                            .and_then(Value::as_array)
                            .map(|r| r.iter().filter_map(Value::as_str).take(3).collect())
                            .unwrap_or_default();
                        if rev.is_empty() {
                            explains.push(word.to_owned());
                        } else {
                            explains.push(format!("{word} ({})", rev.join(", ")));
                        }
                    }
                }
            }
            if !terms.is_empty() || !explains.is_empty() {
                dict.push(DictEntry { pos, terms, explains });
            }
        }
    }

    let mut synonyms = Vec::new();
    if let Some(synsets) = v.get("synsets").and_then(Value::as_array) {
        for syn in synsets {
            if let Some(entries) = syn.get("entry").and_then(Value::as_array) {
                for group in entries {
                    if let Some(list) = group.get("synonym").and_then(Value::as_array) {
                        for w in list.iter().filter_map(Value::as_str) {
                            if !synonyms.contains(&w.to_owned()) && synonyms.len() < 12 {
                                synonyms.push(w.to_owned());
                            }
                        }
                    }
                }
            }
        }
    }

    let mut examples = Vec::new();
    if let Some(exs) = v
        .get("examples")
        .and_then(|e| e.get("example"))
        .and_then(Value::as_array)
    {
        for ex in exs.iter().take(5) {
            if let Some(raw_ex) = ex.get("text").and_then(Value::as_str) {
                let clean = strip_html_tags(raw_ex);
                if !clean.is_empty() {
                    examples.push(ExampleItem {
                        source: clean,
                        target: None,
                    });
                }
            }
        }
    }

    if let Some(alt_blocks) = v.get("alternative_translations").and_then(Value::as_array) {
        for block in alt_blocks {
            if let Some(alt_arr) = block.get("alternative").and_then(Value::as_array) {
                for item in alt_arr.iter().take(6) {
                    if let Some(cand) = item.get("word_postproc").and_then(Value::as_str) {
                        let clean = cand.trim().to_owned();
                        if !clean.is_empty()
                            && clean != translated.trim()
                            && !alternatives.contains(&clean)
                            && alternatives.len() < 10
                        {
                            alternatives.push(clean);
                        }
                    }
                }
            }
        }
    }

    let spell_correction = if cfg.google_use_spell_check {
        v.get("spell").and_then(|sp| {
            sp.get("spell_res")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    sp.get("spell_html_res")
                        .and_then(Value::as_str)
                        .map(strip_html_tags)
                        .filter(|s| !s.is_empty())
                })
        })
    } else {
        None
    };

    let detected = v
        .get("src")
        .and_then(Value::as_str)
        .map(normalize_detected_code)
        .unwrap_or_else(|| source_lang.to_owned());

    Ok(TranslationResult {
        translation: translated.trim().to_owned(),
        source_lang: if source_lang == "auto" {
            detected
        } else {
            source_lang.to_owned()
        },
        target_lang: target_lang.to_owned(),
        phonetics: Phonetics {
            general: src_translit.or(tgt_translit),
            ..Phonetics::default()
        },
        dict,
        synonyms,
        examples,
        alternatives,
        spell_correction,
        ..TranslationResult::default()
    })
}

fn translate_google_cloud(
    text: &str,
    source_lang: &str,
    target_lang: &str,
    _cfg: &TranslationConfig,
) -> Result<TranslationResult, Error> {
    if !host::secret_is_set("google-api-key") {
        return Err(Error::Invalid(
            "Google Cloud API mode requires secret `google-api-key` in Settings -> Plugins".into(),
        ));
    }
    let mut payload = json!({
        "q": text,
        "target": to_google_code(target_lang),
        "format": "text"
    });
    if source_lang != "auto" {
        payload["source"] = Value::String(to_google_code(source_lang).to_owned());
    }
    let body = serialize_json_body_safe(&payload)?;
    let mut req = HttpRequest::post(
        "https://translation.googleapis.com/language/translate/v2",
        body,
    )
    .header("Content-Type", "application/json")
    .header("X-Goog-Api-Key", "{{secret:google-api-key}}");
    req.timeout_ms = Some(15_000);

    let resp = host::fetch(&req)?;
    let body = resp.text();
    check_http_status(resp.status, &body, "Google Cloud Translate")?;

    let v: Value = serde_json::from_str(&body)
        .map_err(|e| Error::Failed(format!("Google Cloud parse error: {e}")))?;
    let first = &v["data"]["translations"][0];
    let translation = first["translatedText"]
        .as_str()
        .ok_or_else(|| Error::Failed("Google Cloud response missing translatedText".into()))?
        .trim()
        .to_owned();
    let detected = first["detectedSourceLanguage"]
        .as_str()
        .map(normalize_detected_code)
        .unwrap_or_else(|| source_lang.to_owned());

    Ok(TranslationResult {
        translation,
        source_lang: if source_lang == "auto" {
            detected
        } else {
            source_lang.to_owned()
        },
        target_lang: target_lang.to_owned(),
        ..TranslationResult::default()
    })
}

fn strip_html_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    for ch in input.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out.replace("&quot;", "\"")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .trim()
        .to_owned()
}

// ---------------------------------------------------------------------------
// 2. Microsoft Translator (Edge Free translatetext + Official Azure)
// ---------------------------------------------------------------------------

fn translate_microsoft(
    text: &str,
    source_lang: &str,
    target_lang: &str,
    cfg: &TranslationConfig,
) -> Result<TranslationResult, Error> {
    let to = to_microsoft_code(target_lang).unwrap_or("en");
    let from = to_microsoft_code(source_lang);

    let (resp_body, azure_base_url) = if cfg.microsoft_mode == "azure" {
        let mut query = format!("api-version=3.0&to={}", percent_encode_rfc3986(to));
        if let Some(f) = from {
            query.push_str(&format!("&from={}", percent_encode_rfc3986(f)));
        }
        let base = cfg.microsoft_azure_base_url();
        let url = format!("{base}/translate?{query}");
        let auth = resolve_endpoint_secret(
            SECRET_GROUP_MICROSOFT,
            LEGACY_SECRET_MICROSOFT,
            &url,
            false,
        )?;
        let EndpointAuth::AttachSecret { secret_name, .. } = auth else {
            return Err(Error::Invalid(
                "Microsoft Azure mode requires a per-origin API key configured via `Translation: Configure API Key for Current Endpoint`"
                    .into(),
            ));
        };
        let body = serialize_json_body_safe(&json!([{ "Text": text }]))?;
        let mut req = HttpRequest::post(&url, body)
            .header("Content-Type", "application/json")
            .header("Ocp-Apim-Subscription-Key", &format!("{{{{secret:{secret_name}}}}}"));
        if let Some(region) = sanitize_azure_region_header(&cfg.microsoft_region) {
            req = req.header("Ocp-Apim-Subscription-Region", &region);
        }
        req.timeout_ms = Some(15_000);
        let resp = host::fetch(&req)?;
        let txt = resp.text();
        check_http_status(resp.status, &txt, "Microsoft Azure Translator")?;
        (txt, Some(base))
    } else {
        let from_param = from.map(percent_encode_rfc3986).unwrap_or_default();
        let url = format!(
            "https://edge.microsoft.com/translate/translatetext?from={from_param}&to={}&isEnterpriseClient=false",
            percent_encode_rfc3986(to)
        );
        let body = serialize_json_body_safe(&json!([text]))?;
        let mut req = HttpRequest::post(&url, body)
            .header("Content-Type", "application/json");
        req.timeout_ms = Some(15_000);
        let resp = host::fetch(&req)?;
        let txt = resp.text();
        check_http_status(resp.status, &txt, "Microsoft Translator")?;
        (txt, None)
    };

    let v: Value = serde_json::from_str(&resp_body)
        .map_err(|e| Error::Failed(format!("Microsoft parse error: {e}")))?;
    let first = v
        .as_array()
        .and_then(|a| a.first())
        .ok_or_else(|| Error::Failed("Microsoft response array is empty".into()))?;
    let translation = first["translations"][0]["text"]
        .as_str()
        .ok_or_else(|| Error::Failed("Microsoft response missing translation text".into()))?
        .trim()
        .to_owned();
    let detected = first["detectedLanguage"]["language"]
        .as_str()
        .map(normalize_detected_code)
        .unwrap_or_else(|| source_lang.to_owned());
    let resolved_src = if source_lang == "auto" {
        detected
    } else {
        source_lang.to_owned()
    };

    let mut dict = Vec::new();
    let mut alternatives = Vec::new();
    if let Some(dict_base) = azure_base_url
        && !text.contains('\n')
        && text.split_whitespace().count() <= 2
        && text.chars().count() <= 40
    {
        if let Some(ms_from) = to_microsoft_code(&resolved_src)
            && ms_from != to
        {
            let dict_url = format!(
                "{dict_base}/dictionary/lookup?api-version=3.0&from={}&to={}",
                percent_encode_rfc3986(ms_from),
                percent_encode_rfc3986(to)
            );
            if let Ok(EndpointAuth::AttachSecret { secret_name, .. }) =
                resolve_endpoint_secret(
                    SECRET_GROUP_MICROSOFT,
                    LEGACY_SECRET_MICROSOFT,
                    &dict_url,
                    false,
                )
            {
                let dbody = serialize_json_body_safe(&json!([{ "Text": text }]))?;
                let mut dreq = HttpRequest::post(&dict_url, dbody)
                    .header("Content-Type", "application/json")
                    .header(
                        "Ocp-Apim-Subscription-Key",
                        &format!("{{{{secret:{secret_name}}}}}"),
                    );
                if let Some(region) = sanitize_azure_region_header(&cfg.microsoft_region) {
                    dreq = dreq.header("Ocp-Apim-Subscription-Region", &region);
                }
                dreq.timeout_ms = Some(6_000);
                if let Ok(dresp) = host::fetch(&dreq)
                    && (200..300).contains(&dresp.status)
                    && let Ok(dv) = serde_json::from_str::<Value>(&dresp.text())
                    && let Some(items) = dv[0]["translations"].as_array()
                {
                    let mut by_pos: BTreeMap<String, Vec<String>> = BTreeMap::new();
                    for item in items.iter().take(12) {
                        let pos = item["posTag"]
                            .as_str()
                            .unwrap_or("")
                            .to_ascii_lowercase();
                        if let Some(disp) = item["displayTarget"].as_str() {
                            let clean = disp.trim().to_owned();
                            if !clean.is_empty() {
                                if !alternatives.contains(&clean) && clean != translation {
                                    alternatives.push(clean.clone());
                                }
                                by_pos.entry(pos).or_default().push(clean);
                            }
                        }
                    }
                    for (pos, terms) in by_pos {
                        dict.push(DictEntry {
                            pos,
                            terms,
                            explains: Vec::new(),
                        });
                    }
                }
            }
        }
    }

    Ok(TranslationResult {
        translation,
        source_lang: resolved_src,
        target_lang: target_lang.to_owned(),
        dict,
        alternatives,
        ..TranslationResult::default()
    })
}

// ---------------------------------------------------------------------------
// 3. OpenAI / Compatible LLM Translator
// ---------------------------------------------------------------------------

/// Renders TranslationPlugin Velocity-style prompt templates with:
/// - `#if($SOURCE_LANGUAGE)...#else...#end` conditionals (falsy when `source_lang == "auto"`)
/// - `${SOURCE_LANGUAGE}` / `$SOURCE_LANGUAGE`, `${TARGET_LANGUAGE}` / `$TARGET_LANGUAGE`,
///   `${TEXT}` / `$TEXT`, and `${DS}` literal `$` escape
/// - `[SYSTEM]` / `[USER]` message section markers
pub fn render_openai_prompt_template(
    template: &str,
    source_lang: &str,
    target_lang: &str,
    text: &str,
) -> (Option<String>, String) {
    let has_explicit_source = !source_lang.trim().is_empty() && source_lang != "auto";
    let src_name = if has_explicit_source {
        to_openai_name(source_lang)
    } else {
        String::new()
    };
    let tgt_name = to_openai_name(target_lang);

    let mut work = template.to_owned();
    if let Ok(if_else_re) = regex::Regex::new(
        r"(?s)#if\s*\(\s*\$\{?SOURCE_LANGUAGE\}?\s*\)(.*?)(?:#else(.*?))?#end",
    ) {
        work = if_else_re
            .replace_all(&work, |caps: &regex::Captures| {
                if has_explicit_source {
                    caps.get(1).map_or("", |m| m.as_str()).to_owned()
                } else {
                    caps.get(2).map_or("", |m| m.as_str()).to_owned()
                }
            })
            .into_owned();
    }

    const DOLLAR_SENTINEL: &str = "\x00OPENIDEA_DS\x00";
    work = work
        .replace("${DS}", DOLLAR_SENTINEL)
        .replace("$DS", DOLLAR_SENTINEL)
        .replace("${SOURCE_LANGUAGE}", &src_name)
        .replace("$SOURCE_LANGUAGE", &src_name)
        .replace("${TARGET_LANGUAGE}", &tgt_name)
        .replace("$TARGET_LANGUAGE", &tgt_name)
        .replace("${TEXT}", text)
        .replace("$TEXT", text)
        .replace(DOLLAR_SENTINEL, "$");

    let trimmed = work.trim();
    if let Some(after_sys) = trimmed.strip_prefix("[SYSTEM]") {
        if let Some((sys_raw, usr_raw)) = after_sys.split_once("[USER]") {
            let sys = sys_raw.trim().to_owned();
            let usr = usr_raw.trim().to_owned();
            return (
                if sys.is_empty() { None } else { Some(sys) },
                if usr.is_empty() { text.to_owned() } else { usr },
            );
        }
        return (None, after_sys.trim().to_owned());
    }
    if let Some((before_usr, after_usr)) = trimmed.split_once("[USER]") {
        let sys_candidate = before_usr.replace("[SYSTEM]", "").trim().to_owned();
        let usr = after_usr.trim().to_owned();
        return (
            if sys_candidate.is_empty() {
                None
            } else {
                Some(sys_candidate)
            },
            if usr.is_empty() { text.to_owned() } else { usr },
        );
    }

    (None, trimmed.to_owned())
}

pub fn parse_openai_sse_delta(data: &str) -> Option<String> {
    let v: Value = serde_json::from_str(data.trim()).ok()?;
    let piece = v
        .get("choices")
        .and_then(|c| c.get(0))
        .and_then(|c0| c0.get("delta"))
        .and_then(|d| d.get("content"))
        .and_then(Value::as_str)?;
    if piece.is_empty() {
        None
    } else {
        Some(piece.to_owned())
    }
}

fn build_openai_chat_payload(
    model: &str,
    messages: &[Value],
    temperature: Option<f64>,
    reasoning_effort: Option<&str>,
    stream: bool,
) -> Value {
    let mut payload = json!({
        "model": model,
        "messages": messages,
    });
    if let Some(temp) = temperature {
        payload["temperature"] = json!(temp);
    }
    if let Some(effort) = reasoning_effort.map(str::trim).filter(|s| !s.is_empty()) {
        payload["reasoning_effort"] = json!(effort);
    }
    if stream {
        payload["stream"] = json!(true);
    }
    payload
}

fn try_openai_stream(
    url: &str,
    auth: &EndpointAuth,
    model: &str,
    temperature: Option<f64>,
    reasoning_effort: Option<&str>,
    messages: &[Value],
) -> Result<Option<String>, Error> {
    let payload = build_openai_chat_payload(model, messages, temperature, reasoning_effort, true);
    let body = serialize_json_body_safe(&payload)?;
    let mut req = HttpRequest::post(url, body)
        .header("Content-Type", "application/json")
        .header("Accept", "text/event-stream");
    if let EndpointAuth::AttachSecret { secret_name, .. } = auth {
        req = req.header("Authorization", &format!("Bearer {{{{secret:{secret_name}}}}}"));
    }
    req.timeout_ms = Some(30_000);

    let stream = match host::fetch_stream(&req) {
        Ok(s) => s,
        Err(err @ Error::Denied(_)) => return Err(err),
        Err(_) => return Ok(None),
    };
    let mut events = stream.events();
    let mut assembled = String::new();
    while let Some(ev) = events.next(15_000).unwrap_or(None) {
        let data = ev.data.trim();
        if data == "[DONE]" {
            break;
        }
        if let Some(delta) = parse_openai_sse_delta(data) {
            assembled.push_str(&delta);
            let msg = json!({ "op": "translation-delta", "delta": delta }).to_string();
            let _ = host::post_view_message("translation", &msg);
            let _ = host::post_view_message("translation-popup", &msg);
        }
    }
    let trimmed = assembled.trim().to_owned();
    if trimmed.is_empty() {
        Ok(None)
    } else {
        Ok(Some(trimmed))
    }
}

fn translate_openai(
    text: &str,
    source_lang: &str,
    target_lang: &str,
    cfg: &TranslationConfig,
    is_document: bool,
    allow_stream: bool,
) -> Result<TranslationResult, Error> {
    let url = cfg.openai_chat_url()?;
    let auth = resolve_endpoint_secret(SECRET_GROUP_OPENAI, LEGACY_SECRET_OPENAI, &url, true)?;

    let custom_template = if is_document {
        cfg.openai_document_prompt.trim()
    } else {
        cfg.openai_translate_prompt.trim()
    };

    let is_short_phrase = !is_document
        && custom_template.is_empty()
        && cfg.openai_structured_dict
        && !text.contains('\n')
        && text.chars().count() <= 80
        && text.split_whitespace().count() <= 4;

    let (messages, using_custom_template) = if !custom_template.is_empty() {
        let (tpl_sys, tpl_usr) =
            render_openai_prompt_template(custom_template, source_lang, target_lang, text);
        let combined_sys = match (tpl_sys, cfg.openai_system_prompt.trim()) {
            (Some(s), "") => Some(s),
            (Some(s), extra) => Some(format!("{s}\n{extra}")),
            (None, "") => None,
            (None, extra) => Some(extra.to_owned()),
        };
        let mut msgs = Vec::new();
        if let Some(sys) = combined_sys {
            msgs.push(json!({ "role": "system", "content": sys }));
        }
        msgs.push(json!({ "role": "user", "content": tpl_usr }));
        (msgs, true)
    } else {
        let src_desc = to_openai_name(source_lang);
        let tgt_desc = to_openai_name(target_lang);
        let mut sys_prompt = if is_short_phrase {
            format!(
                "You are an expert technical translator & bilingual dictionary. Translate from {src_desc} to {tgt_desc}. \
                 Respond ONLY with valid JSON matching: \
                 {{\"translation\":\"primary concise translation\",\"detectedLang\":\"ISO code\",\"phonetic\":\"IPA or empty\",\"dict\":[{{\"pos\":\"noun/verb/adj\",\"terms\":[\"alt1\",\"alt2\"],\"explains\":[\"concise sense\"]}}],\"alternatives\":[\"alt\"],\"examples\":[\"short bilingual example\"]}}."
            )
        } else if is_document {
            format!(
                "You are an expert software documentation translator. Translate from {src_desc} to {tgt_desc}. \
                 Preserve Markdown headings/lists/links, inline code, URLs, comment tokens, and any `[[TT_n]]` placeholders verbatim. Output ONLY the translated content without extra commentary."
            )
        } else {
            format!(
                "You are an expert software engineering translator. Translate the user's text from {src_desc} to {tgt_desc}. \
                 Preserve Markdown formatting, inline code, URLs, placeholders, and identifier tokens accurately. Output ONLY the translated text without commentary."
            )
        };
        if !cfg.openai_system_prompt.trim().is_empty() {
            sys_prompt.push('\n');
            sys_prompt.push_str(cfg.openai_system_prompt.trim());
        }
        (
            vec![
                json!({ "role": "system", "content": sys_prompt }),
                json!({ "role": "user", "content": text }),
            ],
            false,
        )
    };

    let temperature = cfg.effective_openai_temperature();
    let reasoning_effort = cfg.openai_reasoning_effort.as_deref();

    if allow_stream && !is_short_phrase
        && let Some(streamed) = try_openai_stream(
            &url,
            &auth,
            &cfg.openai_model,
            temperature,
            reasoning_effort,
            &messages,
        )?
    {
        return Ok(TranslationResult {
            translation: strip_markdown_code_fence(&streamed),
            source_lang: source_lang.to_owned(),
            target_lang: target_lang.to_owned(),
            ..TranslationResult::default()
        });
    }

    let payload =
        build_openai_chat_payload(&cfg.openai_model, &messages, temperature, reasoning_effort, false);
    let req_body = serialize_json_body_safe(&payload)?;

    let mut req = HttpRequest::post(&url, req_body)
        .header("Content-Type", "application/json");
    if let EndpointAuth::AttachSecret { secret_name, .. } = &auth {
        req = req.header("Authorization", &format!("Bearer {{{{secret:{secret_name}}}}}"));
    }
    req.timeout_ms = Some(30_000);

    let resp = host::fetch(&req)?;
    let body = resp.text();
    check_http_status(resp.status, &body, "OpenAI")?;

    let v: Value = serde_json::from_str(&body)
        .map_err(|e| Error::Failed(format!("OpenAI response parse error: {e}")))?;
    let content = v["choices"][0]["message"]["content"]
        .as_str()
        .ok_or_else(|| Error::Failed("OpenAI response missing choices[0].message.content".into()))?
        .trim();

    if (is_short_phrase || !using_custom_template)
        && let Some(parsed) = try_parse_openai_dict(content, source_lang, target_lang)
        && is_short_phrase
    {
        return Ok(parsed);
    }

    Ok(TranslationResult {
        translation: strip_markdown_code_fence(content),
        source_lang: source_lang.to_owned(),
        target_lang: target_lang.to_owned(),
        ..TranslationResult::default()
    })
}

fn strip_markdown_code_fence(s: &str) -> String {
    let trimmed = s.trim();
    if let Some(rest) = trimmed.strip_prefix("```") {
        let after_lang = rest
            .split_once('\n')
            .map_or(rest, |(_, body)| body);
        if let Some(inner) = after_lang.strip_suffix("```") {
            return inner.trim().to_owned();
        }
    }
    trimmed.to_owned()
}

fn try_parse_openai_dict(
    content: &str,
    source_lang: &str,
    target_lang: &str,
) -> Option<TranslationResult> {
    let cleaned = strip_markdown_code_fence(content);
    let start = cleaned.find('{')?;
    let end = cleaned.rfind('}')?;
    let slice = &cleaned[start..=end];
    let v: Value = serde_json::from_str(slice).ok()?;
    let translation = v.get("translation").and_then(Value::as_str)?.trim().to_owned();
    if translation.is_empty() {
        return None;
    }

    let detected = v
        .get("detectedLang")
        .and_then(Value::as_str)
        .map(normalize_detected_code)
        .unwrap_or_else(|| source_lang.to_owned());
    let phonetic = v
        .get("phonetic")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let mut dict = Vec::new();
    if let Some(arr) = v.get("dict").and_then(Value::as_array) {
        for item in arr.iter().take(6) {
            let pos = item.get("pos").and_then(Value::as_str).unwrap_or("").trim().to_owned();
            let terms = item
                .get("terms")
                .and_then(Value::as_array)
                .map(|t| {
                    t.iter()
                        .filter_map(Value::as_str)
                        .map(|s| s.trim().to_owned())
                        .filter(|s| !s.is_empty())
                        .collect()
                })
                .unwrap_or_default();
            let explains = item
                .get("explains")
                .and_then(Value::as_array)
                .map(|t| {
                    t.iter()
                        .filter_map(Value::as_str)
                        .map(|s| s.trim().to_owned())
                        .filter(|s| !s.is_empty())
                        .collect()
                })
                .unwrap_or_default();
            dict.push(DictEntry { pos, terms, explains });
        }
    }

    let alternatives = v
        .get("alternatives")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty() && s != &translation)
                .collect()
        })
        .unwrap_or_default();

    let examples = v
        .get("examples")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(|s| ExampleItem {
                    source: s.trim().to_owned(),
                    target: None,
                })
                .filter(|e| !e.source.is_empty())
                .collect()
        })
        .unwrap_or_default();

    Some(TranslationResult {
        translation,
        source_lang: if source_lang == "auto" {
            detected
        } else {
            source_lang.to_owned()
        },
        target_lang: target_lang.to_owned(),
        phonetics: Phonetics {
            general: phonetic,
            ..Phonetics::default()
        },
        dict,
        alternatives,
        examples,
        ..TranslationResult::default()
    })
}

// ---------------------------------------------------------------------------
// 4. DeepL API (Free / Pro / Custom)
// ---------------------------------------------------------------------------

fn translate_deepl(
    text: &str,
    source_lang: &str,
    target_lang: &str,
    cfg: &TranslationConfig,
) -> Result<TranslationResult, Error> {
    let url = cfg.deepl_endpoint_url()?;
    let auth = resolve_endpoint_secret(SECRET_GROUP_DEEPL, LEGACY_SECRET_DEEPL, &url, false)?;
    let EndpointAuth::AttachSecret { secret_name, .. } = auth else {
        return Err(Error::Invalid(
            "DeepL requires a per-origin API key configured via `Translation: Configure API Key for Current Endpoint`"
                .into(),
        ));
    };

    let tgt_code = to_deepl_target(target_lang);
    let mut payload = json!({
        "text": [text],
        "target_lang": tgt_code
    });
    if let Some(src_code) = to_deepl_source(source_lang) {
        payload["source_lang"] = Value::String(src_code.to_owned());
    }
    if cfg.deepl_formality != "default" && deepl_supports_formality(tgt_code) {
        payload["formality"] = Value::String(cfg.deepl_formality.clone());
    }

    let req_body = serialize_json_body_safe(&payload)?;
    let mut req = HttpRequest::post(&url, req_body)
        .header("Content-Type", "application/json")
        .header(
            "Authorization",
            &format!("DeepL-Auth-Key {{{{secret:{secret_name}}}}}"),
        );
    req.timeout_ms = Some(15_000);

    let resp = host::fetch(&req)?;
    let body = resp.text();
    check_http_status(resp.status, &body, "DeepL")?;

    let v: Value = serde_json::from_str(&body)
        .map_err(|e| Error::Failed(format!("DeepL parse error: {e}")))?;
    let first = &v["translations"][0];
    let translation = first["text"]
        .as_str()
        .ok_or_else(|| Error::Failed("DeepL response missing translations[0].text".into()))?
        .trim()
        .to_owned();
    let detected = first["detected_source_language"]
        .as_str()
        .map(normalize_detected_code)
        .unwrap_or_else(|| source_lang.to_owned());

    Ok(TranslationResult {
        translation,
        source_lang: if source_lang == "auto" {
            detected
        } else {
            source_lang.to_owned()
        },
        target_lang: target_lang.to_owned(),
        ..TranslationResult::default()
    })
}

// ---------------------------------------------------------------------------
// 5. Youdao Zhiyun API v3 (SHA-256)
// ---------------------------------------------------------------------------

fn translate_youdao(
    text: &str,
    source_lang: &str,
    target_lang: &str,
    cfg: &TranslationConfig,
) -> Result<TranslationResult, Error> {
    if cfg.youdao_app_key.is_empty() || cfg.youdao_app_secret.is_empty() {
        return Err(Error::Invalid(
            "Youdao Translate requires `youdaoAppKey` and `youdaoAppSecret` in Settings -> Translation -> Engines & AI"
                .into(),
        ));
    }

    let salt = next_nonce();
    let curtime = unix_secs_now().to_string();
    let sign = youdao_v3_sign(
        &cfg.youdao_app_key,
        text,
        &salt,
        &curtime,
        &cfg.youdao_app_secret,
    );
    let from = to_youdao_code(source_lang);
    let to = to_youdao_code(target_lang);

    let body = form_urlencode(&[
        ("q", text),
        ("from", from),
        ("to", to),
        ("appKey", &cfg.youdao_app_key),
        ("salt", &salt),
        ("sign", &sign),
        ("signType", "v3"),
        ("curtime", &curtime),
    ]);
    ensure_body_has_no_secret_placeholder(&body)?;

    let mut req = HttpRequest::post("https://openapi.youdao.com/api", body)
        .header("Content-Type", "application/x-www-form-urlencoded");
    req.timeout_ms = Some(15_000);

    let resp = host::fetch(&req)?;
    let resp_text = resp.text();
    check_http_status(resp.status, &resp_text, "Youdao Translate")?;

    let v: Value = serde_json::from_str(&resp_text)
        .map_err(|e| Error::Failed(format!("Youdao response parse error: {e}")))?;
    let err_code = v.get("errorCode").and_then(Value::as_str).unwrap_or("-1");
    if err_code != "0" {
        return Err(Error::Failed(format!("Youdao API errorCode={err_code}")));
    }

    let translation = v
        .get("translation")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
        .trim()
        .to_owned();
    if translation.is_empty() {
        return Err(Error::Failed("Youdao returned empty translation".into()));
    }

    let mut phonetics = Phonetics::default();
    let mut dict = Vec::new();
    let mut alternatives = Vec::new();

    if let Some(basic) = v.get("basic") {
        phonetics.us = basic
            .get("us-phonetic")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        phonetics.uk = basic
            .get("uk-phonetic")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        phonetics.general = basic
            .get("phonetic")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());

        if let Some(explains) = basic.get("explains").and_then(Value::as_array) {
            let lines: Vec<String> = explains
                .iter()
                .filter_map(Value::as_str)
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect();
            for line in &lines {
                if let Some((pos, rest)) = split_pos_prefix(line) {
                    let terms: Vec<String> = rest
                        .split(['；', ';', '，', ','])
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                        .collect();
                    for t in terms.iter().take(3) {
                        if !alternatives.contains(t) && t != &translation {
                            alternatives.push(t.clone());
                        }
                    }
                    dict.push(DictEntry {
                        pos,
                        terms,
                        explains: vec![line.clone()],
                    });
                } else {
                    dict.push(DictEntry {
                        pos: String::new(),
                        terms: vec![line.clone()],
                        explains: vec![line.clone()],
                    });
                }
            }
        }
    }

    if let Some(web_arr) = v.get("web").and_then(Value::as_array) {
        let web_terms: Vec<String> = web_arr
            .iter()
            .filter_map(|item| {
                let k = item.get("key").and_then(Value::as_str)?;
                let vals: Vec<&str> = item
                    .get("value")
                    .and_then(Value::as_array)?
                    .iter()
                    .filter_map(Value::as_str)
                    .collect();
                Some(format!("{k}: {}", vals.join("; ")))
            })
            .collect();
        if !web_terms.is_empty() {
            dict.push(DictEntry {
                pos: "web".into(),
                terms: Vec::new(),
                explains: web_terms,
            });
        }
    }

    let detected = v
        .get("l")
        .and_then(Value::as_str)
        .and_then(|pair| pair.split('2').next())
        .map(normalize_detected_code)
        .unwrap_or_else(|| source_lang.to_owned());

    Ok(TranslationResult {
        translation,
        source_lang: if source_lang == "auto" {
            detected
        } else {
            source_lang.to_owned()
        },
        target_lang: target_lang.to_owned(),
        phonetics,
        dict,
        alternatives,
        ..TranslationResult::default()
    })
}

fn split_pos_prefix(line: &str) -> Option<(String, &str)> {
    let (prefix, rest) = line.split_once('.')?;
    let trimmed = prefix.trim();
    if !trimmed.is_empty()
        && trimmed.len() <= 8
        && trimmed.chars().all(|c| c.is_ascii_alphabetic() || c == '/')
    {
        Some((format!("{trimmed}."), rest.trim()))
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// 6. Baidu Translate API (MD5)
// ---------------------------------------------------------------------------

fn translate_baidu(
    text: &str,
    source_lang: &str,
    target_lang: &str,
    cfg: &TranslationConfig,
) -> Result<TranslationResult, Error> {
    if cfg.baidu_app_id.is_empty() || cfg.baidu_secret_key.is_empty() {
        return Err(Error::Invalid(
            "Baidu Translate requires `baiduAppId` and `baiduSecretKey` in Settings -> Translation -> Engines & AI"
                .into(),
        ));
    }

    let salt = next_nonce();
    let sign = baidu_md5_sign(&cfg.baidu_app_id, text, &salt, &cfg.baidu_secret_key);
    let from = to_baidu_code(source_lang);
    let to = to_baidu_code(target_lang);

    let body = form_urlencode(&[
        ("q", text),
        ("from", from),
        ("to", to),
        ("appid", &cfg.baidu_app_id),
        ("salt", &salt),
        ("sign", &sign),
    ]);
    ensure_body_has_no_secret_placeholder(&body)?;

    let mut req = HttpRequest::post("https://fanyi-api.baidu.com/api/trans/vip/translate", body)
        .header("Content-Type", "application/x-www-form-urlencoded");
    req.timeout_ms = Some(15_000);

    let resp = host::fetch(&req)?;
    let resp_text = resp.text();
    check_http_status(resp.status, &resp_text, "Baidu Translate")?;

    let v: Value = serde_json::from_str(&resp_text)
        .map_err(|e| Error::Failed(format!("Baidu parse error: {e}")))?;
    if let Some(code) = v.get("error_code") {
        let msg = v
            .get("error_msg")
            .and_then(Value::as_str)
            .unwrap_or("unknown error");
        return Err(Error::Failed(format!("Baidu API error {code}: {msg}")));
    }

    let translation = v
        .get("trans_result")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|item| item.get("dst").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
        .trim()
        .to_owned();
    if translation.is_empty() {
        return Err(Error::Failed("Baidu returned empty translation".into()));
    }

    let detected = v
        .get("from")
        .and_then(Value::as_str)
        .map(normalize_detected_code)
        .unwrap_or_else(|| source_lang.to_owned());

    Ok(TranslationResult {
        translation,
        source_lang: if source_lang == "auto" {
            detected
        } else {
            source_lang.to_owned()
        },
        target_lang: target_lang.to_owned(),
        ..TranslationResult::default()
    })
}

// ---------------------------------------------------------------------------
// 7. Alibaba Cloud Machine Translation (RPC HMAC-SHA1)
// ---------------------------------------------------------------------------

fn translate_alibaba(
    text: &str,
    source_lang: &str,
    target_lang: &str,
    cfg: &TranslationConfig,
) -> Result<TranslationResult, Error> {
    if cfg.alibaba_access_key_id.is_empty() || cfg.alibaba_access_key_secret.is_empty() {
        return Err(Error::Invalid(
            "Alibaba Cloud MT requires `alibabaAccessKeyId` and `alibabaAccessKeySecret` in Settings -> Translation -> Engines & AI"
                .into(),
        ));
    }

    let mut params = BTreeMap::new();
    params.insert("AccessKeyId".into(), cfg.alibaba_access_key_id.clone());
    params.insert("Action".into(), "TranslateGeneral".into());
    params.insert("Format".into(), "JSON".into());
    params.insert("FormatType".into(), "text".into());
    params.insert("RegionId".into(), cfg.alibaba_region_id.clone());
    params.insert("Scene".into(), cfg.alibaba_scene.clone());
    params.insert("SignatureMethod".into(), "HMAC-SHA1".into());
    params.insert("SignatureNonce".into(), next_nonce());
    params.insert("SignatureVersion".into(), "1.0".into());
    params.insert("SourceLanguage".into(), to_alibaba_code(source_lang).to_owned());
    params.insert("SourceText".into(), text.to_owned());
    params.insert("TargetLanguage".into(), to_alibaba_code(target_lang).to_owned());
    params.insert("Timestamp".into(), format_utc_iso8601(unix_secs_now()));
    params.insert("Version".into(), "2018-10-12".into());

    let signature = alibaba_rpc_sign("POST", &params, &cfg.alibaba_access_key_secret)?;
    params.insert("Signature".into(), signature);

    let pairs: Vec<(&str, &str)> = params
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let body = form_urlencode(&pairs);
    ensure_body_has_no_secret_placeholder(&body)?;

    let region: String = cfg
        .alibaba_region_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .collect::<String>()
        .to_ascii_lowercase();
    let endpoint = if region.is_empty() {
        "https://mt.cn-hangzhou.aliyuncs.com/".to_owned()
    } else {
        format!("https://mt.{region}.aliyuncs.com/")
    };
    let mut req = HttpRequest::post(&endpoint, body)
        .header("Content-Type", "application/x-www-form-urlencoded");
    req.timeout_ms = Some(15_000);

    let resp = host::fetch(&req)?;
    let resp_text = resp.text();
    check_http_status(resp.status, &resp_text, "Alibaba Cloud MT")?;

    let v: Value = serde_json::from_str(&resp_text)
        .map_err(|e| Error::Failed(format!("Alibaba parse error: {e}")))?;
    let code = v.get("Code").and_then(Value::as_str).unwrap_or("");
    if !code.is_empty() && code != "200" {
        let msg = v.get("Message").and_then(Value::as_str).unwrap_or("");
        return Err(Error::Failed(format!("Alibaba API Code={code}: {msg}")));
    }

    let data = v.get("Data").unwrap_or(&Value::Null);
    let translation = data
        .get("Translated")
        .and_then(Value::as_str)
        .ok_or_else(|| Error::Failed("Alibaba response missing Data.Translated".into()))?
        .trim()
        .to_owned();
    let detected = data
        .get("DetectedLanguage")
        .and_then(Value::as_str)
        .map(normalize_detected_code)
        .unwrap_or_else(|| source_lang.to_owned());

    Ok(TranslationResult {
        translation,
        source_lang: if source_lang == "auto" {
            detected
        } else {
            source_lang.to_owned()
        },
        target_lang: target_lang.to_owned(),
        ..TranslationResult::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use openidea_plugin::HttpResponse;
    use openidea_plugin::mock::MockHost;

    #[test]
    fn verifies_youdao_truncate_and_sha256_vector() {
        assert_eq!(youdao_truncate("hello"), "hello");
        assert_eq!(youdao_truncate("12345678901234567890"), "12345678901234567890");
        assert_eq!(
            youdao_truncate("1234567890abcdefghij12345"),
            "123456789025fghij12345"
        );
        // Check exact 21-char UTF-8 truncation uses char count, not byte length
        let chinese_22 = "一二三四五六七八九十甲乙丙丁戊己庚辛壬癸子丑";
        assert_eq!(youdao_truncate(chinese_22), "一二三四五六七八九十22丙丁戊己庚辛壬癸子丑");

        let sig = youdao_v3_sign("app1", "hello", "salt1", "1700000000", "sec1");
        assert_eq!(sig.len(), 64);
    }

    #[test]
    fn verifies_alibaba_rfc3986_hmac_sha1_signature() {
        let mut params = BTreeMap::new();
        params.insert("Action".into(), "TranslateGeneral".into());
        params.insert("SourceText".into(), "Hello World!".into());
        let sig = alibaba_rpc_sign("POST", &params, "testsecret").unwrap();
        // Canonical query: Action=TranslateGeneral&SourceText=Hello%20World%21
        let expected_canonical = "Action=TranslateGeneral&SourceText=Hello%20World%21";
        let string_to_sign = format!(
            "POST&%2F&{}",
            percent_encode_rfc3986(expected_canonical)
        );
        let mut mac = <Hmac<Sha1> as KeyInit>::new_from_slice(b"testsecret&").unwrap();
        mac.update(string_to_sign.as_bytes());
        assert_eq!(sig, STANDARD.encode(mac.finalize().into_bytes()));
        assert_eq!(format_utc_iso8601(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_utc_iso8601(1_700_000_000), "2023-11-14T22:13:20Z");
    }

    #[test]
    fn google_free_parses_rich_dictionary_alternatives_and_spell() {
        let host = MockHost::install().with_capabilities(&["storage", "net:translate.googleapis.com"]);
        host.on_fetch(|req| {
            assert!(req.url.contains("translate.googleapis.com/translate_a/single"));
            assert!(req.url.contains("dt=at"));
            assert!(req.url.contains("dt=qca"));
            Ok(HttpResponse {
                status: 200,
                headers: vec![],
                body: r#"{
                    "sentences":[{"trans":"缓存","orig":"cach","src_translit":"kaʃ"}],
                    "src":"en",
                    "spell":{"spell_html_res":"<b><i>cache</i></b>","spell_res":"cache"},
                    "alternative_translations":[{"alternative":[{"word_postproc":"缓存"},{"word_postproc":"高速缓冲存储器"}]}],
                    "dict":[{"pos":"noun","terms":["缓存","高速缓存"],"entry":[{"word":"缓存","reverse_translation":["cache"]}]}],
                    "synsets":[{"entry":[{"synonym":["store","buffer"]}]}],
                    "examples":{"example":[{"text":"Clear the <b>cache</b> first."}]}
                }"#.as_bytes().to_vec(),
            })
        });
        let cfg = TranslationConfig::load();
        let res = translate_with_engine(EngineId::Google, "cach", "cach", "auto", "zh-CN", &cfg).unwrap();
        assert_eq!(res.translation, "缓存");
        assert_eq!(res.source_lang, "en");
        assert_eq!(res.spell_correction.as_deref(), Some("cache"));
        assert!(res.alternatives.contains(&"高速缓冲存储器".to_owned()));
        assert_eq!(res.phonetics.general.as_deref(), Some("kaʃ"));
        assert_eq!(res.dict[0].pos, "noun");
        assert_eq!(res.synonyms, vec!["store", "buffer"]);
        assert_eq!(res.examples[0].source, "Clear the cache first.");
    }

    #[test]
    fn openai_velocity_prompt_template_renders_conditionals_and_sections() {
        let tpl = "[SYSTEM]\nRule ${DS}1\n[USER]\n#if($SOURCE_LANGUAGE)From ${SOURCE_LANGUAGE} to ${TARGET_LANGUAGE}:#elseTo ${TARGET_LANGUAGE}:#end ${TEXT}";
        let (sys_auto, usr_auto) = render_openai_prompt_template(tpl, "auto", "zh-CN", "hello");
        assert_eq!(sys_auto.as_deref(), Some("Rule $1"));
        assert_eq!(usr_auto, "To Simplified Chinese (zh-CN): hello");

        let (_sys_explicit, usr_explicit) =
            render_openai_prompt_template(tpl, "en", "ja", "hello");
        assert_eq!(usr_explicit, "From English (en) to Japanese (ja): hello");
    }

    #[test]
    fn microsoft_edge_translatetext_and_azure_work() {
        let host = MockHost::install().with_capabilities(&[
            "storage",
            "secrets",
            "net:edge.microsoft.com",
            "net:api.cognitive.microsofttranslator.com",
        ]);
        host.on_fetch(|req| {
            if req.url.contains("edge.microsoft.com/translate/translatetext") {
                assert!(req.url.contains("isEnterpriseClient=false"));
                assert!(req.url.contains("to=zh-Hans"));
                assert!(!req.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("Authorization")));
                let body: Value = serde_json::from_slice(req.body.as_ref().unwrap()).unwrap();
                assert_eq!(body, serde_json::json!(["token"]));
                Ok(HttpResponse {
                    status: 200,
                    headers: vec![],
                    body: r#"[{"detectedLanguage":{"language":"en","score":1.0},"translations":[{"text":"令牌","to":"zh-Hans"}]}]"#.as_bytes().to_vec(),
                })
            } else if req.url.contains("/dictionary/lookup") {
                Ok(HttpResponse {
                    status: 200,
                    headers: vec![],
                    body: r#"[{"translations":[{"displayTarget":"令牌","posTag":"NOUN"}]}]"#.as_bytes().to_vec(),
                })
            } else {
                Ok(HttpResponse {
                    status: 200,
                    headers: vec![],
                    body: r#"[{"detectedLanguage":{"language":"en"},"translations":[{"text":"令牌","to":"zh-Hans"}]}]"#.as_bytes().to_vec(),
                })
            }
        });
        let cfg = TranslationConfig::load();
        let r1 = translate_with_engine(EngineId::Microsoft, "token", "token", "auto", "zh-CN", &cfg).unwrap();
        assert_eq!(r1.translation, "令牌");
        assert_eq!(r1.source_lang, "en");
        assert!(host.requests().iter().all(|r| !r.url.contains("/translate/auth")));

        // Azure mode requires a per-origin key slot (legacy shared secret alone is refused)
        host.set_setting("microsoftMode", "\"azure\"");
        host.set_setting("microsoftRegion", "\"eastasia\"");
        host.set_secret("microsoft-api-key", "az-legacy-shared");
        let cfg_az = TranslationConfig::load();
        assert!(translate_with_engine(EngineId::Microsoft, "token", "token", "en", "zh-CN", &cfg_az).is_err());
        let (ms_slot, _) = crate::config::endpoint_secret_slot(
            SECRET_GROUP_MICROSOFT,
            crate::config::MICROSOFT_DEFAULT_ORIGIN,
        )
        .unwrap();
        host.set_secret(&ms_slot, "az-secret");
        let r2 = translate_with_engine(EngineId::Microsoft, "token", "token", "en", "zh-CN", &cfg_az).unwrap();
        assert_eq!(r2.translation, "令牌");
        assert_eq!(r2.dict[0].pos, "noun");
        let az_req = host.requests().into_iter().rfind(|r| r.url.contains("api.cognitive.microsofttranslator.com/translate")).unwrap();
        assert!(az_req.headers.contains(&("Ocp-Apim-Subscription-Key".into(), "az-secret".into())));
        assert!(az_req.headers.contains(&("Ocp-Apim-Subscription-Region".into(), "eastasia".into())));
    }

    #[test]
    fn check_http_status_formats_429_and_strips_html_errors() {
        let err_429 = check_http_status(
            429,
            "<html><head><title>Sorry...</title><style>body{}</style></head><body>Blocked</body></html>",
            "Google Translate",
        )
        .unwrap_err()
        .to_string();
        assert!(err_429.contains("Google Translate HTTP 429"));
        assert!(err_429.contains("Microsoft Translator"));
        assert!(!err_429.contains("<html>"));
        assert!(!err_429.contains("<style>"));

        let err_502 = check_http_status(
            502,
            "<html><head><style>body{color:red}</style><script>alert(1)</script></head><body><h1>502 Bad Gateway</h1><p>Upstream down</p></body></html>",
            "Microsoft Translator",
        )
        .unwrap_err()
        .to_string();
        assert!(err_502.contains("Microsoft Translator HTTP 502: 502 Bad Gateway Upstream down"));
        assert!(!err_502.contains("color:red"));
        assert!(!err_502.contains("alert(1)"));
    }

    #[test]
    fn openai_supports_structured_dict_ollama_and_fallback() {
        let host = MockHost::install().with_capabilities(&["storage", "secrets", "net:api.openai.com", "net:localhost"]);
        let (openai_slot, _) = crate::config::endpoint_secret_slot(
            SECRET_GROUP_OPENAI,
            crate::config::OPENAI_DEFAULT_ORIGIN,
        )
        .unwrap();
        host.set_secret(&openai_slot, "sk-openai-1");
        host.on_fetch(|req| {
            let body: Value = serde_json::from_slice(req.body.as_ref().unwrap()).unwrap();
            let user_text = body["messages"][1]["content"].as_str().unwrap();
            if user_text == "idempotent" {
                Ok(HttpResponse {
                    status: 200,
                    headers: vec![],
                    body: serde_json::json!({
                        "choices": [{
                            "message": {
                                "content": "```json\n{\"translation\":\"幂等的\",\"detectedLang\":\"en\",\"phonetic\":\"/ˌaɪdɛmˈpoʊtənt/\",\"dict\":[{\"pos\":\"adj.\",\"terms\":[\"幂等的\"]}],\"alternatives\":[\"等幂的\"],\"examples\":[\"Idempotent operations are safe to retry.\"]}\n```"
                            }
                        }]
                    }).to_string().into_bytes(),
                })
            } else {
                Ok(HttpResponse {
                    status: 200,
                    headers: vec![],
                    body: serde_json::json!({
                        "choices": [{ "message": { "content": "普通文本译文" } }]
                    }).to_string().into_bytes(),
                })
            }
        });
        let cfg = TranslationConfig::load();
        let dict_res = translate_with_engine(EngineId::Openai, "idempotent", "idempotent", "auto", "zh-CN", &cfg).unwrap();
        assert_eq!(dict_res.translation, "幂等的");
        assert_eq!(dict_res.phonetics.general.as_deref(), Some("/ˌaɪdɛmˈpoʊtənt/"));
        assert_eq!(dict_res.alternatives, vec!["等幂的"]);
        let first_req = host.requests().into_iter().next().unwrap();
        assert!(
            first_req
                .headers
                .contains(&("Authorization".into(), "Bearer sk-openai-1".into()))
        );

        // Fallback plain text on local loopback works keyless and MUST NOT attach OpenAI's API key!
        host.set_setting("openaiBaseUrl", "\"http://localhost:11434/v1\"");
        let cfg_local = TranslationConfig::load();
        let plain_res = translate_with_engine(EngineId::Openai, "hello", "hello", "auto", "zh-CN", &cfg_local).unwrap();
        assert_eq!(plain_res.translation, "普通文本译文");
        let local_req = host.requests().into_iter().last().unwrap();
        assert!(local_req.url.starts_with("http://localhost:11434/"));
        assert!(
            !local_req
                .headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("Authorization")),
            "loopback endpoint must not receive stored openai-api-key"
        );
    }

    #[test]
    fn openai_key_is_isolated_per_origin_and_refuses_provider_switch_and_plain_http() {
        let host = MockHost::install().with_capabilities(&[
            "storage",
            "secrets",
            "net:api.openai.com",
            "net:api.deepseek.com",
            "net:api.openai.com.evil.com",
            "net:127.0.0.1",
            "net:localhost",
            "net:::1",
        ]);
        // Existing legacy shared key MUST be refused even at default https://api.openai.com
        // (and even if an old bound_origin storage entry was left behind).
        host.set_secret("openai-api-key", "sk-openai-legacy-shared");
        openidea_plugin::host::storage::set("bound_origin:openai-api-key", "https://api.openai.com")
            .unwrap();
        host.on_fetch(|_| {
            Ok(HttpResponse {
                status: 200,
                headers: vec![],
                body: serde_json::json!({
                    "choices": [{ "message": { "content": "译文" } }]
                })
                .to_string()
                .into_bytes(),
            })
        });

        let cfg_openai = TranslationConfig::load();
        let long_sentence = "This is a longer sentence that exercises the streaming and regular paths.";
        assert!(
            translate_with_engine(EngineId::Openai, "hello", "hello", "en", "zh-CN", &cfg_openai)
                .is_err(),
            "legacy shared key must be refused on short request at default OpenAI origin"
        );
        assert!(
            translate_with_engine(
                EngineId::Openai,
                long_sentence,
                long_sentence,
                "en",
                "zh-CN",
                &cfg_openai
            )
            .is_err(),
            "legacy shared key must be refused on streaming request at default OpenAI origin"
        );
        assert_eq!(host.requests().len(), 0);

        // Loopback still works keyless even when an unmigrated legacy key exists in keychain.
        host.set_setting("openaiBaseUrl", "\"http://127.0.0.1:11434/v1\"");
        translate_with_engine(
            EngineId::Openai,
            "hello",
            "hello",
            "en",
            "zh-CN",
            &TranslationConfig::load(),
        )
        .unwrap();
        assert!(
            !host
                .requests()
                .last()
                .unwrap()
                .headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("Authorization"))
        );

        // Explicitly store a key in the per-origin slot for https://api.openai.com.
        host.set_setting("openaiBaseUrl", "\"https://api.openai.com/v1\"");
        let (openai_slot, _) = crate::config::endpoint_secret_slot(
            SECRET_GROUP_OPENAI,
            crate::config::OPENAI_DEFAULT_ORIGIN,
        )
        .unwrap();
        host.set_secret(&openai_slot, "sk-openai-origin-a");
        let res = translate_with_engine(
            EngineId::Openai,
            long_sentence,
            long_sentence,
            "en",
            "zh-CN",
            &TranslationConfig::load(),
        )
        .unwrap();
        assert_eq!(res.translation, "译文");
        let req_count_after_openai = host.requests().len();
        assert!(req_count_after_openai >= 2);
        assert!(
            host.requests()
                .last()
                .unwrap()
                .headers
                .contains(&("Authorization".into(), "Bearer sk-openai-origin-a".into()))
        );

        // Switching to another provider, alternate port, spoofed suffix, or plain HTTP remote
        // must fail before issuing ANY HTTP request (neither stream nor regular fetch).
        for rejected_url in [
            "https://api.deepseek.com/v1",
            "https://api.openai.com:8443/v1",
            "https://api.openai.com.evil.com/v1",
            "http://api.deepseek.com/v1",
            "http://api.openai.com/v1",
            "https://api.openai.com@evil.com/v1",
        ] {
            host.set_setting("openaiBaseUrl", &serde_json::to_string(rejected_url).unwrap());
            let cfg_bad = TranslationConfig::load();
            assert!(
                translate_with_engine(EngineId::Openai, "hello", "hello", "en", "zh-CN", &cfg_bad)
                    .is_err(),
                "expected refusal for short request to {rejected_url}"
            );
            assert!(
                translate_with_engine(
                    EngineId::Openai,
                    long_sentence,
                    long_sentence,
                    "en",
                    "zh-CN",
                    &cfg_bad
                )
                .is_err(),
                "expected refusal for streaming-eligible request to {rejected_url}"
            );
            assert_eq!(
                host.requests().len(),
                req_count_after_openai,
                "must not send any request to {rejected_url}"
            );
        }

        // Loopback HTTP (including IPv6 [::1]) and unconfigured loopback HTTPS stay usable keyless
        // without leaking any stored API key.
        assert_eq!(
            resolve_endpoint_secret(
                SECRET_GROUP_OPENAI,
                LEGACY_SECRET_OPENAI,
                "http://[::1]:11434/v1/chat/completions",
                true,
            )
            .unwrap(),
            EndpointAuth::KeylessLoopback {
                origin: "http://[::1]:11434".to_owned(),
            }
        );
        for loopback_url in [
            "http://127.0.0.1:11434/v1",
            "http://localhost:11434/v1",
            "https://localhost:8443/v1",
        ] {
            host.set_setting("openaiBaseUrl", &serde_json::to_string(loopback_url).unwrap());
            let cfg_lb = TranslationConfig::load();
            let lb_res = translate_with_engine(
                EngineId::Openai,
                long_sentence,
                long_sentence,
                "en",
                "zh-CN",
                &cfg_lb,
            )
            .unwrap();
            assert_eq!(lb_res.translation, "译文");
            let last_req = host.requests().into_iter().last().unwrap();
            assert!(
                !last_req
                    .headers
                    .iter()
                    .any(|(k, _)| k.eq_ignore_ascii_case("Authorization")),
                "must not attach stored key to unconfigured loopback {loopback_url}"
            );
        }

        // Configuring DeepSeek stores into its own separate slot; replacing DeepSeek's key
        // never alters or leaks into OpenAI's slot.
        let (deepseek_slot, _) = crate::config::endpoint_secret_slot(
            SECRET_GROUP_OPENAI,
            "https://api.deepseek.com",
        )
        .unwrap();
        assert_ne!(openai_slot, deepseek_slot);
        host.set_secret(&deepseek_slot, "sk-deepseek-origin-b");
        host.set_setting("openaiBaseUrl", "\"https://api.deepseek.com/v1\"");
        translate_with_engine(EngineId::Openai, "hello", "hello", "en", "zh-CN", &TranslationConfig::load())
            .unwrap();
        let ds_req = host.requests().into_iter().last().unwrap();
        assert!(ds_req.url.starts_with("https://api.deepseek.com/"));
        assert!(
            ds_req
                .headers
                .contains(&("Authorization".into(), "Bearer sk-deepseek-origin-b".into()))
        );

        // Returning to OpenAI sends ONLY OpenAI's own slot key (never DeepSeek's key).
        host.set_setting("openaiBaseUrl", "\"https://api.openai.com/v1\"");
        translate_with_engine(EngineId::Openai, "hello", "hello", "en", "zh-CN", &TranslationConfig::load())
            .unwrap();
        let back_req = host.requests().into_iter().last().unwrap();
        assert!(back_req.url.starts_with("https://api.openai.com/"));
        assert!(
            back_req
                .headers
                .contains(&("Authorization".into(), "Bearer sk-openai-origin-a".into()))
        );
        assert!(
            !back_req
                .headers
                .iter()
                .any(|(_, v)| v.contains("sk-deepseek-origin-b"))
        );

        // Deleting OpenAI's slot refuses OpenAI completely even while DeepSeek's slot is set.
        openidea_plugin::host::secret_delete(&openai_slot).unwrap();
        let count_before_deleted = host.requests().len();
        assert!(
            translate_with_engine(EngineId::Openai, "hello", "hello", "en", "zh-CN", &TranslationConfig::load())
                .is_err()
        );
        assert_eq!(host.requests().len(), count_before_deleted);
    }

    #[test]
    fn deepl_and_microsoft_custom_endpoints_require_https_and_per_origin_slots() {
        let host = MockHost::install().with_capabilities(&[
            "storage",
            "secrets",
            "net:deepl-proxy.example.com",
            "net:azure-proxy.example.com",
            "net:localhost",
        ]);
        // Legacy shared secrets alone must be refused.
        host.set_secret("deepl-api-key", "dl-legacy-shared");
        host.set_secret("microsoft-api-key", "az-legacy-shared");
        host.on_fetch(|req| {
            if req.url.contains("deepl-proxy") {
                assert!(
                    req.headers
                        .contains(&("Authorization".into(), "DeepL-Auth-Key dl-custom-key".into()))
                );
                Ok(HttpResponse {
                    status: 200,
                    headers: vec![],
                    body: r#"{"translations":[{"detected_source_language":"EN","text":"你好"}]}"#
                        .as_bytes()
                        .to_vec(),
                })
            } else if req.url.contains("/dictionary/lookup") {
                assert!(
                    req.headers
                        .contains(&("Ocp-Apim-Subscription-Key".into(), "az-custom-key".into()))
                );
                Ok(HttpResponse {
                    status: 200,
                    headers: vec![],
                    body: r#"[{"translations":[{"displayTarget":"令牌","posTag":"NOUN"}]}]"#
                        .as_bytes()
                        .to_vec(),
                })
            } else {
                assert!(
                    req.headers
                        .contains(&("Ocp-Apim-Subscription-Key".into(), "az-custom-key".into()))
                );
                Ok(HttpResponse {
                    status: 200,
                    headers: vec![],
                    body: r#"[{"detectedLanguage":{"language":"en"},"translations":[{"text":"令牌","to":"zh-Hans"}]}]"#
                        .as_bytes()
                        .to_vec(),
                })
            }
        });

        // DeepL custom rejects plain HTTP (even localhost) and unconfigured HTTPS.
        host.set_setting("deeplTier", "\"custom\"");
        host.set_setting("deeplCustomUrl", "\"http://localhost:8080/v2/translate\"");
        assert!(translate_with_engine(EngineId::Deepl, "hello", "hello", "en", "zh-CN", &TranslationConfig::load()).is_err());

        host.set_setting("deeplCustomUrl", "\"https://deepl-proxy.example.com/v2/translate\"");
        assert!(translate_with_engine(EngineId::Deepl, "hello", "hello", "en", "zh-CN", &TranslationConfig::load()).is_err());
        assert_eq!(host.requests().len(), 0);

        let (dl_slot, _) = crate::config::endpoint_secret_slot(
            SECRET_GROUP_DEEPL,
            "https://deepl-proxy.example.com",
        )
        .unwrap();
        host.set_secret(&dl_slot, "dl-custom-key");
        let dl = translate_with_engine(EngineId::Deepl, "hello", "hello", "en", "zh-CN", &TranslationConfig::load()).unwrap();
        assert_eq!(dl.translation, "你好");

        // Microsoft Azure custom rejects plain HTTP and unconfigured HTTPS.
        let count_after_dl = host.requests().len();
        host.set_setting("microsoftMode", "\"azure\"");
        host.set_setting("microsoftCustomEndpoint", "\"http://azure-proxy.example.com\"");
        assert!(translate_with_engine(EngineId::Microsoft, "token", "token", "en", "zh-CN", &TranslationConfig::load()).is_err());

        host.set_setting("microsoftCustomEndpoint", "\"https://azure-proxy.example.com\"");
        assert!(translate_with_engine(EngineId::Microsoft, "token", "token", "en", "zh-CN", &TranslationConfig::load()).is_err());
        assert_eq!(host.requests().len(), count_after_dl);

        let (az_slot, _) = crate::config::endpoint_secret_slot(
            SECRET_GROUP_MICROSOFT,
            "https://azure-proxy.example.com",
        )
        .unwrap();
        host.set_secret(&az_slot, "az-custom-key");
        let ms = translate_with_engine(EngineId::Microsoft, "token", "token", "en", "zh-CN", &TranslationConfig::load()).unwrap();
        assert_eq!(ms.translation, "令牌");
        assert_eq!(ms.dict[0].pos, "noun");
    }

    #[test]
    fn deepl_youdao_baidu_alibaba_all_work() {
        let host = MockHost::install().with_capabilities(&[
            "storage",
            "secrets",
            "net:api-free.deepl.com",
            "net:openapi.youdao.com",
            "net:fanyi-api.baidu.com",
            "net:mt.cn-hangzhou.aliyuncs.com",
        ]);
        host.set_secret("deepl-api-key", "dl-legacy");
        host.set_setting("deeplFormality", "\"more\"");
        // Legacy shared deepl-api-key must be refused even at official api-free.deepl.com.
        assert!(
            translate_with_engine(EngineId::Deepl, "hello", "hello", "auto", "zh-CN", &TranslationConfig::load())
                .is_err()
        );
        let (dl_free_slot, _) = crate::config::endpoint_secret_slot(
            SECRET_GROUP_DEEPL,
            crate::config::DEEPL_FREE_ORIGIN,
        )
        .unwrap();
        host.set_secret(&dl_free_slot, "dl-key");
        host.set_setting("youdaoAppKey", "\"yd-app\"");
        host.set_setting("youdaoAppSecret", "\"yd-sec\"");
        host.set_setting("baiduAppId", "\"bd-app\"");
        host.set_setting("baiduSecretKey", "\"bd-sec\"");
        host.set_setting("alibabaAccessKeyId", "\"ali-id\"");
        host.set_setting("alibabaAccessKeySecret", "\"ali-sec\"");

        host.on_fetch(|req| {
            if req.url.contains("api-free.deepl.com") {
                let body: Value = serde_json::from_slice(req.body.as_ref().unwrap()).unwrap();
                // ZH-HANS does not support formality so DeepL skips it!
                assert!(body.get("formality").is_none());
                Ok(HttpResponse {
                    status: 200,
                    headers: vec![],
                    body: r#"{"translations":[{"detected_source_language":"EN","text":"你好"}]}"#.as_bytes().to_vec(),
                })
            } else if req.url.contains("openapi.youdao.com") {
                Ok(HttpResponse {
                    status: 200,
                    headers: vec![],
                    body: r#"{"errorCode":"0","l":"en2zh-CHS","translation":["你好"],"basic":{"us-phonetic":"həˈloʊ","explains":["int. 你好；哈喽"]}}"#.as_bytes().to_vec(),
                })
            } else if req.url.contains("fanyi-api.baidu.com") {
                Ok(HttpResponse {
                    status: 200,
                    headers: vec![],
                    body: r#"{"from":"en","to":"zh","trans_result":[{"src":"hello","dst":"你好"}]}"#.as_bytes().to_vec(),
                })
            } else {
                Ok(HttpResponse {
                    status: 200,
                    headers: vec![],
                    body: r#"{"Code":"200","Data":{"Translated":"你好","DetectedLanguage":"en"}}"#.as_bytes().to_vec(),
                })
            }
        });

        let cfg = TranslationConfig::load();
        for engine in [EngineId::Deepl, EngineId::Youdao, EngineId::Baidu, EngineId::Alibaba] {
            let r = translate_with_engine(engine, "hello", "hello", "auto", "zh-CN", &cfg).unwrap();
            assert_eq!(r.translation, "你好");
            assert_eq!(r.source_lang, "en");
        }
    }

    #[test]
    fn openai_optional_temperature_and_reasoning_effort_matrix() {
        let msgs = vec![json!({ "role": "user", "content": "Translate" })];

        // 1. Both omitted
        let p1 = build_openai_chat_payload("gpt-6-luna", &msgs, None, None, false);
        assert!(p1.get("temperature").is_none());
        assert!(p1.get("reasoning_effort").is_none());
        assert!(p1.get("stream").is_none());

        // 2. Explicit 0.0 temperature, reasoning_effort omitted
        let p2 = build_openai_chat_payload("gpt-6-luna", &msgs, Some(0.0), None, false);
        assert_eq!(p2["temperature"], json!(0.0));
        assert!(p2.get("reasoning_effort").is_none());

        // 3. Explicit temperature + reasoning_effort = "none" with streaming enabled
        let p3 = build_openai_chat_payload("gpt-6-luna", &msgs, Some(0.1), Some("none"), true);
        assert_eq!(p3["temperature"], json!(0.1));
        assert_eq!(p3["reasoning_effort"], json!("none"));
        assert_eq!(p3["stream"], json!(true));

        // 4. Temperature omitted + reasoning_effort = "medium"
        let p4 = build_openai_chat_payload("gpt-6-luna", &msgs, None, Some("medium"), false);
        assert!(p4.get("temperature").is_none());
        assert_eq!(p4["reasoning_effort"], json!("medium"));

        // End-to-end config + HTTP payload verification across all 4 combinations + custom value
        let host = MockHost::install().with_capabilities(&[
            "storage",
            "net:localhost",
        ]);
        host.set_setting("openaiBaseUrl", "\"http://localhost:11434/v1\"");
        host.set_setting("openaiModel", "\"gpt-6-luna\"");
        host.on_fetch(|_| {
            Ok(HttpResponse {
                status: 200,
                headers: vec![],
                body: r#"{"choices":[{"message":{"content":"你好"}}]}"#.as_bytes().to_vec(),
            })
        });

        // Case A: temperature disabled, reasoning_effort default
        host.set_setting("openaiSendTemperature", "false");
        host.set_setting("openaiReasoningEffort", "\"\"");
        let cfg = TranslationConfig::load();
        let _ = translate_with_engine(EngineId::Openai, "hello", "hello", "en", "zh-CN", &cfg).unwrap();
        let last_body: Value = serde_json::from_slice(host.requests().last().unwrap().body.as_ref().unwrap()).unwrap();
        assert!(last_body.get("temperature").is_none());
        assert!(last_body.get("reasoning_effort").is_none());

        // Case B: temperature 0.0 enabled, reasoning_effort omitted
        host.set_setting("openaiSendTemperature", "true");
        host.set_setting("openaiTemperature", "0.0");
        let cfg = TranslationConfig::load();
        let _ = translate_with_engine(EngineId::Openai, "hello", "hello", "en", "zh-CN", &cfg).unwrap();
        let last_body: Value = serde_json::from_slice(host.requests().last().unwrap().body.as_ref().unwrap()).unwrap();
        assert_eq!(last_body["temperature"], json!(0.0));
        assert!(last_body.get("reasoning_effort").is_none());

        // Case C: temperature 0.1 + reasoning_effort = "none"
        host.set_setting("openaiTemperature", "0.1");
        host.set_setting("openaiReasoningEffort", "\"none\"");
        let cfg = TranslationConfig::load();
        let _ = translate_with_engine(EngineId::Openai, "hello", "hello", "en", "zh-CN", &cfg).unwrap();
        let last_body: Value = serde_json::from_slice(host.requests().last().unwrap().body.as_ref().unwrap()).unwrap();
        assert_eq!(last_body["temperature"], json!(0.1));
        assert_eq!(last_body["reasoning_effort"], json!("none"));

        // Case D: temperature disabled + custom reasoning_effort
        host.set_setting("openaiSendTemperature", "false");
        host.set_setting("openaiReasoningEffort", "\"custom\"");
        host.set_setting("openaiReasoningEffortCustom", "\"xhigh\"");
        let cfg = TranslationConfig::load();
        let _ = translate_with_engine(EngineId::Openai, "hello", "hello", "en", "zh-CN", &cfg).unwrap();
        let last_body: Value = serde_json::from_slice(host.requests().last().unwrap().body.as_ref().unwrap()).unwrap();
        assert!(last_body.get("temperature").is_none());
        assert_eq!(last_body["reasoning_effort"], json!("xhigh"));
    }

    #[test]
    fn all_engine_body_paths_prevent_secret_placeholder_expansion_after_host_substitution() {
        let host = MockHost::install().with_capabilities(&[
            "storage",
            "secrets",
            "net:translation.googleapis.com",
            "net:edge.microsoft.com",
            "net:api.cognitive.microsofttranslator.com",
            "net:api.openai.com",
            "net:api-free.deepl.com",
            "net:openapi.youdao.com",
            "net:fanyi-api.baidu.com",
            "net:mt.cn-hangzhou.aliyuncs.com",
        ]);
        let (openai_slot, _) = crate::config::endpoint_secret_slot(
            SECRET_GROUP_OPENAI,
            crate::config::OPENAI_DEFAULT_ORIGIN,
        )
        .unwrap();
        let (deepl_slot, _) = crate::config::endpoint_secret_slot(
            SECRET_GROUP_DEEPL,
            crate::config::DEEPL_FREE_ORIGIN,
        )
        .unwrap();
        let (ms_slot, _) = crate::config::endpoint_secret_slot(
            SECRET_GROUP_MICROSOFT,
            crate::config::MICROSOFT_DEFAULT_ORIGIN,
        )
        .unwrap();

        host.set_secret("openai-api-key", "DUMMY_LEGACY_OPENAI_KEY");
        host.set_secret(&openai_slot, "DUMMY_OPENAI_ORIGIN_KEY");
        host.set_secret(&deepl_slot, "DUMMY_DEEPL_ORIGIN_KEY");
        host.set_secret(&ms_slot, "DUMMY_MS_ORIGIN_KEY");
        host.set_secret("google-api-key", "DUMMY_GOOGLE_CLOUD_KEY");

        host.set_setting("googleMode", "\"cloud-api\"");
        host.set_setting("microsoftMode", "\"azure\"");
        host.set_setting("microsoftRegion", "\"eastasia-{{secret:openai-api-key}}\"");
        host.set_setting(
            "openaiSystemPrompt",
            "\"Never expand {{secret:google-api-key}}\"",
        );
        host.set_setting("youdaoAppKey", "\"yd-app\"");
        host.set_setting("youdaoAppSecret", "\"yd-sec\"");
        host.set_setting("baiduAppId", "\"bd-app\"");
        host.set_setting("baiduSecretKey", "\"bd-sec\"");
        host.set_setting("alibabaAccessKeyId", "\"ali-id\"");
        host.set_setting("alibabaAccessKeySecret", "\"ali-sec\"");

        host.on_fetch(|req| {
            if req.url.contains("translation.googleapis.com") {
                Ok(HttpResponse {
                    status: 200,
                    headers: vec![],
                    body: r#"{"data":{"translations":[{"translatedText":"谷歌译文","detectedSourceLanguage":"en"}]}}"#
                        .as_bytes()
                        .to_vec(),
                })
            } else if req.url.contains("api.openai.com") {
                let body: Value = serde_json::from_slice(req.body.as_ref().unwrap()).unwrap();
                if body.get("stream").and_then(Value::as_bool) == Some(true) {
                    Ok(HttpResponse {
                        status: 200,
                        headers: vec![("Content-Type".into(), "text/event-stream".into())],
                        body: "data: {\"choices\":[{\"delta\":{\"content\":\"流式译文\"}}]}\n\ndata: [DONE]\n\n"
                            .as_bytes()
                            .to_vec(),
                    })
                } else {
                    Ok(HttpResponse {
                        status: 200,
                        headers: vec![],
                        body: r#"{"choices":[{"message":{"content":"常规译文"}}]}"#
                            .as_bytes()
                            .to_vec(),
                    })
                }
            } else if req.url.contains("api-free.deepl.com") {
                Ok(HttpResponse {
                    status: 200,
                    headers: vec![],
                    body: r#"{"translations":[{"detected_source_language":"EN","text":"DeepL译文"}]}"#
                        .as_bytes()
                        .to_vec(),
                })
            } else if req.url.contains("microsofttranslator.com") || req.url.contains("edge.microsoft.com") {
                Ok(HttpResponse {
                    status: 200,
                    headers: vec![],
                    body: r#"[{"detectedLanguage":{"language":"en"},"translations":[{"text":"微软译文","to":"zh-Hans"}]}]"#
                        .as_bytes()
                        .to_vec(),
                })
            } else if req.url.contains("openapi.youdao.com") {
                Ok(HttpResponse {
                    status: 200,
                    headers: vec![],
                    body: r#"{"errorCode":"0","l":"en2zh-CHS","translation":["有道译文"]}"#
                        .as_bytes()
                        .to_vec(),
                })
            } else if req.url.contains("fanyi-api.baidu.com") {
                Ok(HttpResponse {
                    status: 200,
                    headers: vec![],
                    body: r#"{"from":"en","to":"zh","trans_result":[{"src":"x","dst":"百度译文"}]}"#
                        .as_bytes()
                        .to_vec(),
                })
            } else {
                Ok(HttpResponse {
                    status: 200,
                    headers: vec![],
                    body: r#"{"Code":"200","Data":{"Translated":"阿里译文","DetectedLanguage":"en"}}"#
                        .as_bytes()
                        .to_vec(),
                })
            }
        });

        let hostile_sentence = format!(
            "Do not leak {{{{secret:openai-api-key}}}} or {{{{secret:{openai_slot}}}}} or {{{{secret:google-api-key}}}} across providers"
        );
        let cfg = TranslationConfig::load();

        // Exercise Google Cloud, Microsoft Azure, OpenAI (streaming), OpenAI (non-streaming), DeepL, Youdao, Baidu, Alibaba
        translate_with_engine(EngineId::Google, &hostile_sentence, &hostile_sentence, "en", "zh-CN", &cfg).unwrap();
        translate_with_engine(EngineId::Microsoft, &hostile_sentence, &hostile_sentence, "en", "zh-CN", &cfg).unwrap();
        translate_with_engine(EngineId::Openai, &hostile_sentence, &hostile_sentence, "en", "zh-CN", &cfg).unwrap();
        let mut cfg_openai_non_stream = cfg.clone();
        cfg_openai_non_stream.engine = EngineId::Openai;
        translate_hover_document(&hostile_sentence, "en", "zh-CN", &cfg_openai_non_stream).unwrap();
        translate_with_engine(EngineId::Deepl, &hostile_sentence, &hostile_sentence, "en", "zh-CN", &cfg).unwrap();
        translate_with_engine(EngineId::Youdao, &hostile_sentence, &hostile_sentence, "en", "zh-CN", &cfg).unwrap();
        translate_with_engine(EngineId::Baidu, &hostile_sentence, &hostile_sentence, "en", "zh-CN", &cfg).unwrap();
        translate_with_engine(EngineId::Alibaba, &hostile_sentence, &hostile_sentence, "en", "zh-CN", &cfg).unwrap();

        // Also test Microsoft Edge free mode
        host.set_setting("microsoftMode", "\"edge-free\"");
        translate_with_engine(EngineId::Microsoft, &hostile_sentence, &hostile_sentence, "en", "zh-CN", &TranslationConfig::load()).unwrap();

        let requests = host.requests();
        assert!(requests.len() >= 9);
        let all_secrets = [
            "DUMMY_LEGACY_OPENAI_KEY",
            "DUMMY_OPENAI_ORIGIN_KEY",
            "DUMMY_DEEPL_ORIGIN_KEY",
            "DUMMY_MS_ORIGIN_KEY",
            "DUMMY_GOOGLE_CLOUD_KEY",
        ];
        let mut saw_openai_stream = false;
        let mut saw_openai_non_stream = false;
        for req in &requests {
            let body_bytes = req.body.as_ref().expect("POST engine request must have a body");
            let body_str = std::str::from_utf8(body_bytes).unwrap();
            for secret in &all_secrets {
                assert!(
                    !body_str.contains(secret),
                    "request to {} leaked secret `{secret}` in body: {body_str}",
                    req.url
                );
            }
            assert!(
                !body_str.contains("{{secret:"),
                "outgoing body to {} still contained raw placeholder: {body_str}",
                req.url
            );
            // Verify JSON requests still decode to the exact original hostile text!
            if req.headers.iter().any(|(k, v)| k.eq_ignore_ascii_case("content-type") && v.contains("application/json")) {
                let parsed: Value = serde_json::from_slice(body_bytes).unwrap();
                if req.url.contains("translation.googleapis.com") {
                    assert_eq!(parsed["q"].as_str().unwrap(), hostile_sentence);
                } else if req.url.contains("api.openai.com") {
                    if parsed.get("stream").and_then(Value::as_bool) == Some(true) {
                        saw_openai_stream = true;
                    } else {
                        saw_openai_non_stream = true;
                    }
                    assert_eq!(parsed["messages"][1]["content"].as_str().unwrap(), hostile_sentence);
                } else if req.url.contains("api-free.deepl.com") {
                    assert_eq!(parsed["text"][0].as_str().unwrap(), hostile_sentence);
                }
            }
            // Verify Microsoft region header did not expand any secret placeholder
            if let Some((_, region_hdr)) = req.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("Ocp-Apim-Subscription-Region")) {
                for secret in &all_secrets {
                    assert!(!region_hdr.contains(secret), "region header leaked secret: {region_hdr}");
                }
            }
        }
        assert!(saw_openai_stream, "expected OpenAI streaming request");
        assert!(saw_openai_non_stream, "expected OpenAI non-streaming request");
    }
}
