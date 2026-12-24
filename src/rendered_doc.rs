//! Rendered doc comment translation (`rendered-doc` provider, API 1.25).
//!
//! Like TranslationPlugin's "Translate Documentation" action in JetBrains IDEs:
//! the IDE renders a doc comment, the user toggles its translation from the
//! rendered view, and the rendered HTML is replaced in place by the translated
//! one. Code (`<code>`, `<pre>`, …) and markup stay untouched; toggling back
//! shows the original without editing the source.

use crate::config::TranslationConfig;
use crate::storage::{load_json, save_json};
use md5::Md5;
use openidea_plugin::Error;
use openidea_plugin::rendered_doc::RenderedDoc;
use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::Digest;

pub const STORAGE_KEY: &str = "rendered-doc:v1";
const MAX_ENTRIES: usize = 64;
const MAX_HTML_BYTES: usize = 128 * 1024;
const MAX_TEXT_BYTES: usize = 64 * 1024;

/// The menu's command argument for `renderedDoc.context`: the clicked doc comment.
#[derive(Debug, Deserialize)]
pub(crate) struct RenderedDocArg {
    pub path: String,
    pub style: String,
    pub start: u32,
    pub end: u32,
    pub text: String,
    pub html: String,
}

impl RenderedDocArg {
    pub fn parse(arg: Option<&str>) -> Result<Self, Error> {
        let raw = arg.ok_or_else(|| Error::Invalid("Missing rendered doc argument".into()))?;
        let parsed: Self = serde_json::from_str(raw)
            .map_err(|e| Error::Invalid(format!("Invalid rendered doc argument: {e}")))?;
        if parsed.path.is_empty()
            || parsed.path.len() > 4096
            || parsed.text.len() > MAX_TEXT_BYTES
            || parsed.html.len() > MAX_HTML_BYTES
            || !matches!(parsed.style.as_str(), "block" | "line")
            || parsed.start > parsed.end
        {
            return Err(Error::Invalid("Invalid rendered doc argument".into()));
        }
        Ok(parsed)
    }

    pub fn key(&self) -> String {
        doc_key(&self.path, &self.style, &self.text)
    }
}

fn doc_key(path: &str, style: &str, text: &str) -> String {
    format!(
        "{path}\0{style}\0{}",
        hex::encode(Md5::digest(text.as_bytes()))
    )
}

/// What identifies a usable cached translation: the translator and language pair it came from.
pub(crate) fn translator_token(cfg: &TranslationConfig) -> String {
    format!(
        "{}|{}|{}|{}|{}|{}",
        cfg.engine.as_str(),
        cfg.source_language,
        cfg.target_language,
        cfg.primary_language,
        cfg.secondary_language,
        cfg.target_language_selection
    )
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Entry {
    key: String,
    translated_html: String,
    engine: String,
    token: String,
    #[serde(default)]
    disabled: bool,
    #[serde(default)]
    has_error: bool,
}

/// Translated rendered doc comments of this session, persisted so an idle instance
/// reclaim keeps the toggles.
#[derive(Default)]
pub(crate) struct RenderedDocs {
    entries: Vec<Entry>,
}

impl RenderedDocs {
    pub fn load() -> Self {
        let entries: Vec<Entry> = load_json(STORAGE_KEY).unwrap_or_default();
        let mut docs = Self { entries };
        docs.trim();
        docs
    }

    fn trim(&mut self) {
        if self.entries.len() > MAX_ENTRIES {
            let excess = self.entries.len() - MAX_ENTRIES;
            self.entries.drain(..excess);
        }
    }

    fn save(&self) {
        let _ = save_json(STORAGE_KEY, &self.entries);
    }

    fn find(&self, key: &str) -> Option<&Entry> {
        self.entries.iter().find(|e| e.key == key)
    }

    fn find_mut(&mut self, key: &str) -> Option<&mut Entry> {
        self.entries.iter_mut().find(|e| e.key == key)
    }

    /// The alternate HTML to show for `doc`, or `None` to keep the IDE's own.
    pub fn render(&self, doc: &RenderedDoc) -> Option<String> {
        let key = doc_key(&doc.path, &doc.style, &doc.text);
        let entry = self.find(&key)?;
        (!entry.disabled).then(|| entry.translated_html.clone())
    }

    /// Whether an earlier translation can be shown again without translating again.
    pub fn can_reuse(&self, key: &str, token: &str) -> bool {
        self.find(key)
            .is_some_and(|e| e.token == token && !e.has_error)
    }

    /// Shows the cached translation again (after "Show Original Documentation").
    pub fn enable(&mut self, key: &str) -> bool {
        let Some(entry) = self.find_mut(key) else {
            return false;
        };
        if !entry.disabled {
            return false;
        }
        entry.disabled = false;
        self.save();
        true
    }

    /// Hides the translation for the comment ("Show Original Documentation").
    pub fn disable(&mut self, key: &str) -> bool {
        let Some(entry) = self.find_mut(key) else {
            return false;
        };
        if entry.disabled {
            return false;
        }
        entry.disabled = true;
        self.save();
        true
    }

    /// Stores a finished translation (or the error shown in its place).
    pub fn store(&mut self, key: &str, html: String, engine: &str, token: &str, has_error: bool) {
        self.entries.retain(|e| e.key != key);
        self.entries.push(Entry {
            key: key.to_owned(),
            translated_html: html,
            engine: engine.to_owned(),
            token: token.to_owned(),
            disabled: false,
            has_error,
        });
        self.trim();
        self.save();
    }
}

/// The HTML of a rendered doc comment prepared for one translation request.
#[derive(Debug)]
pub(crate) struct ProtectedHtml {
    pub query: String,
    tokens: Vec<String>,
    prefix: String,
}

fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn decode_entities(text: &str) -> String {
    text.replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn is_protected_tag(name: &str) -> bool {
    matches!(
        name,
        "code" | "pre" | "kbd" | "samp" | "var" | "script" | "style" | "textarea"
    )
}

fn is_void_tag(name: &str) -> bool {
    matches!(
        name,
        "area"
            | "base"
            | "br"
            | "col"
            | "embed"
            | "hr"
            | "img"
            | "input"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}

/// The index just past the `>` closing the tag starting at `start`, respecting quoted attributes.
fn tag_end(html: &str, start: usize) -> Option<usize> {
    let bytes = html.as_bytes();
    let mut quote = 0u8;
    let mut i = start + 1;
    while i < bytes.len() {
        let b = bytes[i];
        if quote != 0 {
            if b == quote {
                quote = 0;
            }
        } else if b == b'"' || b == b'\'' {
            quote = b;
        } else if b == b'>' {
            return Some(i + 1);
        }
        i += 1;
    }
    None
}

/// `(name, closing, self_closing)` for an ordinary tag; `None` for comments/doctype.
fn tag_info(tag: &str) -> Option<(String, bool, bool)> {
    let inner = tag.strip_prefix('<')?.strip_suffix('>')?.trim();
    if inner.starts_with('!') || inner.starts_with('?') {
        return None;
    }
    let closing = inner.starts_with('/');
    let body = inner.strip_prefix('/').unwrap_or(inner).trim_start();
    let name: String = body
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    if name.is_empty() {
        return None;
    }
    Some((name.to_ascii_lowercase(), closing, inner.ends_with('/')))
}

/// The index just past the close tag matching an opening tag of `name`, nesting counted.
fn matching_close(html: &str, from: usize, name: &str) -> Option<usize> {
    let mut depth = 1usize;
    let mut i = from;
    while i < html.len() {
        let rel = html[i..].find('<')?;
        let start = i + rel;
        if html[start..].starts_with("<!--") {
            let end = html[start + 4..].find("-->").map(|e| start + 4 + e + 3)?;
            i = end;
            continue;
        }
        let end = tag_end(html, start)?;
        if let Some((tag, closing, self_closing)) = tag_info(&html[start..end]) {
            if tag == name {
                if closing {
                    depth -= 1;
                    if depth == 0 {
                        return Some(end);
                    }
                } else if !self_closing && !is_void_tag(&tag) {
                    depth += 1;
                }
            }
        }
        i = end;
    }
    None
}

fn push_token(out: &mut String, tokens: &mut Vec<String>, prefix: &str, raw: &str) {
    let index = tokens.len();
    tokens.push(raw.to_owned());
    out.push_str(&format!("[[{prefix}{index}]]"));
}

/// Replaces HTML markup and protected elements (`code`, `pre`, …) with placeholders so
/// only the prose is sent to the translator.
pub(crate) fn protect_html(html: &str) -> ProtectedHtml {
    let mut prefix = "TT_".to_owned();
    while html.contains(&format!("[[{prefix}")) {
        prefix.push('_');
    }
    let mut tokens = Vec::new();
    let mut out = String::new();
    let mut i = 0;
    while i < html.len() {
        if html.as_bytes()[i] == b'<' {
            if html[i..].starts_with("<!--")
                && let Some(end_rel) = html[i + 4..].find("-->")
            {
                let end = i + 4 + end_rel + 3;
                push_token(&mut out, &mut tokens, &prefix, &html[i..end]);
                i = end;
                continue;
            }
            if let Some(end) = tag_end(html, i)
                && let Some((name, closing, self_closing)) = tag_info(&html[i..end])
            {
                if !closing
                    && !self_closing
                    && is_protected_tag(&name)
                    && let Some(close_end) = matching_close(html, end, &name)
                {
                    push_token(&mut out, &mut tokens, &prefix, &html[i..close_end]);
                    i = close_end;
                    continue;
                }
                push_token(&mut out, &mut tokens, &prefix, &html[i..end]);
                i = end;
                continue;
            }
        }
        let step = html[i..].chars().next().map_or(1, char::len_utf8);
        let next = html[i + step..]
            .find('<')
            .map_or(html.len(), |p| i + step + p);
        out.push_str(&decode_entities(&html[i..next]));
        i = next;
    }
    ProtectedHtml {
        query: out.trim().to_owned(),
        tokens,
        prefix,
    }
}

/// Writes the translation back into the markup. `None` when a placeholder was lost,
/// duplicated or altered beyond recognition (the caller then keeps the original).
pub(crate) fn restore_html(translated: &str, protected: &ProtectedHtml) -> Option<String> {
    let pattern = format!(
        r"[\[［]\s*[\[［]\s*{}\s*(\d+)\s*[\]］]\s*[\]］]",
        regex::escape(&protected.prefix)
    );
    let re = Regex::new(&pattern).ok()?;
    let mut counts = vec![0usize; protected.tokens.len()];
    for caps in re.captures_iter(translated) {
        let index: usize = caps.get(1)?.as_str().parse().ok()?;
        let slot = counts.get_mut(index)?;
        *slot += 1;
    }
    if counts.iter().any(|&c| c != 1) {
        return None;
    }
    let mut out = String::new();
    let mut last = 0;
    for caps in re.captures_iter(translated) {
        let whole = caps.get(0)?;
        let index: usize = caps.get(1)?.as_str().parse().ok()?;
        out.push_str(&escape_html(&translated[last..whole.start()]));
        out.push_str(protected.tokens.get(index)?);
        last = whole.end();
    }
    out.push_str(&escape_html(&translated[last..]));
    Some(out)
}

/// Whether `html` has any prose to translate (markup-only comments stay as they are).
pub(crate) fn has_translatable_text(protected: &ProtectedHtml) -> bool {
    protected.query.chars().any(|c| c.is_alphabetic())
}

/// The original documentation followed by the error, as upstream shows a failed translation.
pub(crate) fn error_html(html: &str, message: &str, zh: bool) -> String {
    let label = if zh {
        "翻译失败"
    } else {
        "Translation failed"
    };
    format!(
        r#"{html}<div class="cm-openidea-renderedDocError"><strong>{}:</strong> {}</div>"#,
        label,
        escape_html(message.trim())
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protects_markup_and_code_and_restores_them() {
        let html = r#"<div class="cm-openidea-renderedDocBody"><p>The <code>String</code> class represents strings.</p></div><dl class="cm-openidea-renderedDocSections"><dt>Params:</dt><dd><code>name</code> – the name</dd></dl>"#;
        let p = protect_html(html);
        assert!(p.query.contains("The "));
        assert!(p.query.contains(" class represents strings."));
        assert!(!p.query.contains("<code>"));
        assert!(!p.query.contains("String"));
        assert!(p.query.contains("Params:"));
        // A translator keeps placeholders and translates the prose.
        let translated = p
            .query
            .replace("class represents strings", "类表示字符串")
            .replace("the name", "名称");
        let restored = restore_html(&translated, &p).unwrap();
        assert!(restored.contains("<code>String</code>"));
        assert!(restored.contains("<code>name</code>"));
        assert!(restored.contains("类表示字符串"));
        assert!(restored.contains("名称"));
        assert!(
            restored.contains("<dl class=\"cm-openidea-renderedDocSections\"><dt>Params:</dt>")
        );
    }

    #[test]
    fn tolerates_spaces_and_full_width_brackets_in_placeholders() {
        let p = protect_html("<p>The <code>String</code> class</p>");
        let spaced = p
            .query
            .replace("[[", "[ [")
            .replace("]]", " ] ]")
            .replace("The ", "这个 ")
            .replace(" class", " 类");
        let restored = restore_html(&spaced, &p).unwrap();
        assert!(restored.contains("这个 "), "{restored}");
        assert!(restored.contains("<code>String</code>"), "{restored}");
        assert!(restored.contains(" 类</p>"), "{restored}");
        let full_width = spaced.replace("[ [", "［［").replace(" ] ]", "］］");
        let restored = restore_html(&full_width, &p).unwrap();
        assert!(restored.contains("这个 "), "{restored}");
        assert!(restored.contains("<code>String</code>"), "{restored}");
        assert!(restored.contains(" 类</p>"), "{restored}");
    }

    #[test]
    fn rejects_lost_or_duplicated_placeholders() {
        let p = protect_html("<p>The <code>x</code> value</p>");
        assert!(restore_html("The value", &p).is_none());
        let doubled = format!("{} {}", p.query, p.query);
        assert!(restore_html(&doubled, &p).is_none());
    }

    #[test]
    fn escapes_translated_text() {
        let p = protect_html("<p>Text</p>");
        let translated = p.query.replace("Text", "<b>tag</b>");
        let restored = restore_html(&translated, &p).unwrap();
        assert!(restored.contains("&lt;b&gt;tag&lt;/b&gt;"));
    }

    #[test]
    fn preserves_pre_blocks_verbatim() {
        let html = "<p>Run this.</p><pre><code>String s = \"&lt;x&gt;\";\nint n = 1;</code></pre>";
        let p = protect_html(html);
        assert!(!p.query.contains("int n"));
        let restored = restore_html(&p.query.replace("Run this.", "运行这个。"), &p).unwrap();
        assert!(restored.contains("<pre><code>String s = \"&lt;x&gt;\";\nint n = 1;</code></pre>"));
        assert!(restored.contains("运行这个。"));
    }

    #[test]
    fn handles_multibyte_utf8_text_segments_without_panicking() {
        let html = r#"<dl class="cm-openidea-renderedDocSections"><dt>参数:</dt><dd><code>name</code> – 名称 < 非标签</dd></dl>"#;
        let p = protect_html(html);
        assert!(p.query.contains("参数:"));
        assert!(p.query.contains("名称 < 非标签"));
        let restored = restore_html(&p.query, &p).unwrap();
        assert!(restored.contains("<dt>参数:</dt>"));
        assert!(restored.contains("<code>name</code>"));
        assert!(restored.contains("名称 &lt; 非标签"));
    }

    #[test]
    fn key_identifies_the_comment_and_its_text() {
        let a = doc_key("/p/A.java", "block", "/** Doc. */");
        let b = doc_key("/p/A.java", "block", "/** Doc. */");
        let c = doc_key("/p/A.java", "block", "/** Doc! */");
        assert_eq!(a, b);
        assert_ne!(a, c);
    }

    #[test]
    fn toggle_reuses_a_usable_translation_and_disables_it() {
        let _host = openidea_plugin::mock::MockHost::install();
        let doc = RenderedDoc {
            path: "/p/A.java".into(),
            language: "java".into(),
            style: "block".into(),
            start: 0,
            end: 5,
            text: "text".into(),
            html: "<p>Doc</p>".into(),
        };
        let key = doc_key("/p/A.java", "block", "text");
        let mut docs = RenderedDocs::default();
        assert!(!docs.can_reuse(&key, "tok"));
        docs.store(&key, "<p>译文</p>".into(), "google", "tok", false);
        assert!(docs.can_reuse(&key, "tok"));
        assert!(!docs.can_reuse(&key, "other"));
        assert_eq!(docs.render(&doc), Some("<p>译文</p>".into()));
        assert!(docs.disable(&key));
        assert_eq!(docs.render(&doc), None);
        assert!(docs.enable(&key));
        assert_eq!(docs.render(&doc), Some("<p>译文</p>".into()));
    }
}
