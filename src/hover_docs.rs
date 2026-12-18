//! Opt-in translations for native language-server mouse documentation.
use crate::{TranslationPlugin, config::TranslationConfig, engines::translate_hover_document};
use openidea_plugin::{
    host,
    hover_append::{HoverAppendProvider, HoverDocumentation},
};
use pulldown_cmark::{Event, Parser, Tag};
use regex::Regex;
use std::{collections::VecDeque, ops::Range, sync::LazyLock};

const CACHE_CAP: usize = 24;

#[derive(Default)]
pub(crate) struct HoverTranslations(VecDeque<(String, String)>);

impl HoverTranslations {
    pub(crate) fn clear(&mut self) {
        self.0.clear();
    }
}

impl HoverAppendProvider for TranslationPlugin {
    fn append_hover(&mut self, doc: &HoverDocumentation) -> Option<String> {
        if !host::setting_bool("translateNativeHoverDocs").unwrap_or(false) {
            return None;
        }
        let prepared = Prepared::new(doc)?;
        let cfg = TranslationConfig::load();
        let target = if cfg.target_language == "auto" {
            &cfg.primary_language
        } else {
            &cfg.target_language
        };
        if prepared.already_in_target_language(target) {
            return None;
        }
        // Auto-detect from the documentation rather than the programming language.
        // Do not apply the regular panel's primary/secondary language switching.
        let key = format!(
            "{}\0{}\0{}\0{}",
            cfg.engine.as_str(),
            target,
            doc.kind,
            doc.value
        );
        if cfg.cache_enabled
            && let Some((_, v)) = self.hover_docs.0.iter().find(|(k, _)| *k == key)
        {
            return Some(v.clone());
        }
        let result = translate_hover_document(&prepared.query, "auto", target, &cfg).ok()?;
        let translated = result.translation.trim();
        if translated.is_empty() || translated == prepared.query.trim() {
            return None;
        }
        let answer = prepared.restore(translated)?;
        if cfg.cache_enabled {
            if self.hover_docs.0.len() == CACHE_CAP {
                self.hover_docs.0.pop_front();
            }
            self.hover_docs.0.push_back((key, answer.clone()));
        }
        Some(answer)
    }
}

struct Prepared<'a> {
    query: String,
    prose: String,
    protected: Vec<&'a str>,
    marker: String,
    markdown: bool,
}

static LINK_OR_TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r#"(?i)\{\{\s*secret:[^{}\r\n]+\}\}|https?://[^\s<>]+|\{@(?:link|linkplain|code|literal|value)\s+[^}]+\}|\b[a-z_][a-z0-9_]*(?:\.[a-z_][a-z0-9_]*){2,}\b|#[a-z_$][a-z0-9_$]*\([^()\r\n]*\)"#,
).expect("valid protection pattern")
});
static PLAIN_SIGNATURE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"(?m)^\s*(?:(?:public|private|protected|static|final|abstract|class|interface|enum|fn|def|func|function|type|struct|const|let|var)\s+[^\n]+|[\w.$]+\s*\([^\n]*\)(?:\s*[:;][^\n]*)?)\s*$",
).expect("valid signature pattern")
});
static LIBRARY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?mi)^\s*(?:库|library)\s*[:：][^\n]+$").expect("valid library pattern")
});

fn mark(query: &mut String, prefix: &str, count: usize) {
    use std::fmt::Write;
    let _ = write!(query, "[[{prefix}{count}]]");
}

impl<'a> Prepared<'a> {
    fn new(doc: &'a HoverDocumentation) -> Option<Self> {
        let markdown = match doc.kind.as_str() {
            "markdown" => true,
            "plaintext" => false,
            _ => return None,
        };
        let input = doc.value.trim();
        if input.is_empty() || input.len() > 16 * 1024 {
            return None;
        }
        let mut omit: Vec<Range<usize>> = LIBRARY.find_iter(input).map(|m| m.range()).collect();
        let mut protect: Vec<Range<usize>> = Vec::new();
        if markdown {
            for (event, range) in Parser::new(input).into_offset_iter() {
                match event {
                    // Leading fenced code is normally the LSP signature, already visible above.
                    Event::Start(Tag::CodeBlock(_)) if range.start == 0 => omit.push(range),
                    Event::Start(Tag::CodeBlock(_) | Tag::Link { .. } | Tag::Image { .. })
                    | Event::Code(_)
                    | Event::Html(_)
                    | Event::InlineHtml(_) => protect.push(range),
                    _ => {}
                }
            }
        }
        // Some servers return bare signatures instead of Markdown code blocks.
        // Only skip declarations before the first blank line, not prose below.
        let first_block = input.split_once("\n\n").map_or(input, |(a, _)| a);
        if PLAIN_SIGNATURE.is_match(first_block)
            && first_block
                .lines()
                .filter(|s| !s.trim().is_empty())
                .all(|s| PLAIN_SIGNATURE.is_match(s))
        {
            omit.push(0..first_block.len());
        }
        // Prefer Markdown parser spans over lexical URL/identifier spans.
        let lexical: Vec<_> = LINK_OR_TOKEN
            .find_iter(input)
            .map(|m| m.range())
            .filter(|r| !protect.iter().any(|p| p.start < r.end && r.start < p.end))
            .collect();
        protect.extend(lexical);
        omit.sort_by_key(|r| (r.start, r.end));
        protect.retain(|p| !omit.iter().any(|o| o.start < p.end && p.start < o.end));
        let mut spans: Vec<(Range<usize>, bool)> = protect
            .into_iter()
            .map(|r| (r, true))
            .chain(omit.into_iter().map(|r| (r, false)))
            .collect();
        spans.sort_by_key(|(r, _)| (r.start, std::cmp::Reverse(r.end)));
        let mut prefix = "TT_".to_owned();
        while input.contains(&format!("[[{prefix}")) {
            prefix.push('_');
        }
        let mut output = Self {
            query: String::new(),
            prose: String::new(),
            protected: Vec::new(),
            marker: prefix,
            markdown,
        };
        let mut prose = String::new();
        let mut cursor = 0;
        for (range, keep) in spans {
            if range.start < cursor {
                // Overlapping parser ranges are nested (e.g. code inside a link).
                // An unexpected partial overlap is safer left untranslated.
                if range.end > cursor {
                    return None;
                }
                continue;
            }
            let before = &input[cursor..range.start];
            output.query.push_str(before);
            prose.push_str(before);
            if keep {
                mark(&mut output.query, &output.marker, output.protected.len());
                output.protected.push(&input[range.clone()]);
            } else {
                output.query.push('\n');
                prose.push('\n');
            }
            cursor = range.end;
        }
        output.query.push_str(&input[cursor..]);
        prose.push_str(&input[cursor..]);
        let has_words = prose
            .split(|c: char| !c.is_alphabetic())
            .any(|s| s.chars().count() >= 2);
        if !has_words && !prose.chars().any(|c| c.is_alphabetic() && !c.is_ascii()) {
            return None;
        }
        // A lone identifier is not a documentation sentence.
        if prose
            .trim()
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_.$:#".contains(c))
        {
            return None;
        }
        output.query = output.query.trim().to_owned();
        if output.query.contains("{{secret:") {
            return None;
        }
        output.prose = prose;
        Some(output)
    }

    fn already_in_target_language(&self, target: &str) -> bool {
        let mut han = 0usize;
        let mut kana = 0usize;
        let mut hangul = 0usize;
        let mut latin = 0usize;
        for ch in self.prose.chars() {
            match ch as u32 {
                0x3040..=0x30FF | 0x31F0..=0x31FF => kana += 1,
                0xAC00..=0xD7AF | 0x1100..=0x11FF | 0x3130..=0x318F => hangul += 1,
                0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0xF900..=0xFAFF => han += 1,
                _ if ch.is_ascii_alphabetic() || (0x00C0..=0x024F).contains(&(ch as u32)) => {
                    latin += 1;
                }
                _ => {}
            }
        }
        let tgt = target.trim();
        if tgt.eq_ignore_ascii_case("zh-CN")
            || tgt.eq_ignore_ascii_case("zh-TW")
            || tgt.eq_ignore_ascii_case("zh")
        {
            han > 0 && han * 2 >= latin && kana == 0 && hangul == 0
        } else if tgt.eq_ignore_ascii_case("ja") {
            kana > 0
        } else if tgt.eq_ignore_ascii_case("ko") {
            hangul > 0
        } else {
            false
        }
    }

    fn restore(self, translated: &str) -> Option<String> {
        let mut out = translated.to_owned();
        if !self.protected.is_empty() {
            let pattern = format!(r"\[\[\s*{}(\d+)\s*\]\]", regex::escape(&self.marker));
            let re = Regex::new(&pattern).ok()?;
            let mut counts = vec![0usize; self.protected.len()];
            for caps in re.captures_iter(translated) {
                let idx = caps.get(1)?.as_str().parse::<usize>().ok()?;
                let slot = counts.get_mut(idx)?;
                *slot += 1;
            }
            if counts.into_iter().any(|c| c != 1) {
                return None;
            }
            out = re
                .replace_all(translated, |caps: &regex::Captures| {
                    caps.get(1)
                        .and_then(|m| m.as_str().parse::<usize>().ok())
                        .and_then(|idx| self.protected.get(idx))
                        .copied()
                        .unwrap_or("")
                        .to_owned()
                })
                .into_owned();
        }
        if out.contains(&format!("[[{}", self.marker)) {
            return None;
        }
        if !self.markdown {
            // Plain LSP text must not accidentally introduce Markdown commands/links.
            out = out.chars().fold(String::new(), |mut acc, c| {
                if r"\`*_{}[]<>()#+-.!|".contains(c) {
                    acc.push('\\');
                }
                acc.push(c);
                acc
            });
        }
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openidea_plugin::{HttpResponse, mock::MockHost};

    fn doc(lang: &str, value: &str) -> HoverDocumentation {
        HoverDocumentation {
            language: lang.to_owned(),
            kind: "markdown".into(),
            value: value.to_owned(),
        }
    }

    #[test]
    fn jdk_third_party_local_and_other_languages_keep_prose() {
        for (language, body) in [
            ("java", "Compares this string to the specified object."),
            (
                "java",
                "Builds the dependency configuration for the engine.",
            ),
            ("java", "Returns a project-local model."),
            ("typescript", "Returns the normalized operating mode."),
            ("python", "Yield the items one by one."),
            ("rust", "Returns a mutable reference to the value."),
        ] {
            let d = doc(
                language,
                &format!(
                    "```{language}\nvalue()\n```\n\n{body}\n\n库: org.flowable:flowable:6.8.1"
                ),
            );
            assert_eq!(Prepared::new(&d).expect(language).query, body);
        }
    }

    #[test]
    fn skips_signature_only_and_retains_code_links_and_examples() {
        assert!(
            Prepared::new(&doc(
                "java",
                "```java\npublic boolean equals(Object o)\n```"
            ))
            .is_none()
        );
        assert!(Prepared::new(&doc("java", "public boolean equals(Object o)")).is_none());
        let d = doc(
            "java",
            "Compares with `equals()`. [See JDK](https://example.org/api).\n\n```java\nx.equals(y);\n```",
        );
        let p = Prepared::new(&d).unwrap();
        assert_eq!(p.protected.len(), 3);
        let t = p.query.replace("Compares with", "比较");
        let restored = p.restore(&t).unwrap();
        assert!(restored.contains("`equals()`"));
        assert!(restored.contains("[See JDK](https://example.org/api)"));
        assert!(restored.contains("x.equals(y);"));
        assert!(Prepared::new(&d).unwrap().restore("译文缺少代码").is_none());
    }

    #[test]
    fn plaintext_and_secret_like_documentation_are_safe() {
        let mut d = doc(
            "python",
            "Explains a literal {{secret:example}} and [label](https://example.org).",
        );
        d.kind = "plaintext".into();
        let p = Prepared::new(&d).unwrap();
        assert!(!p.query.contains("{{secret:"));
        let translated = p.query.replace("Explains a literal", "解释");
        assert!(p.restore(&translated).unwrap().contains(r"\[label\]"));
    }

    #[test]
    fn opt_in_only_no_stream_and_reuses_session_translation() {
        let host = MockHost::install().with_capabilities(&["net:127.0.0.1", "storage", "secrets"]);
        let mut p = TranslationPlugin::default();
        let d = doc("java", "Compares this string to the specified object.");
        assert!(p.append_hover(&d).is_none());
        assert_eq!(host.requests().len(), 0);
        host.set_setting("translateNativeHoverDocs", "true");
        host.set_setting("engine", "\"openai\"");
        host.set_setting("openaiBaseUrl", "\"http://127.0.0.1:18453/v1\"");
        host.on_fetch(|req| {
            let body = String::from_utf8_lossy(req.body.as_deref().unwrap_or_default());
            assert!(!body.contains("\"stream\":true"));
            assert!(body.contains("Compares this string"));
            Ok(HttpResponse {
                status: 200,
                headers: vec![],
                body: br#"{"choices":[{"message":{"content":"\u6bd4\u8f83\u5b57\u7b26\u4e32"}}]}"#
                    .to_vec(),
            })
        });
        assert_eq!(p.append_hover(&d).as_deref(), Some("比较字符串"));
        assert_eq!(p.append_hover(&d).as_deref(), Some("比较字符串"));
        assert_eq!(host.requests().len(), 1);
        host.set_setting("translateNativeHoverDocs", "false");
        assert!(p.append_hover(&d).is_none());
        assert_eq!(host.requests().len(), 1);
    }

    #[test]
    fn skips_same_language_non_latin_docs_and_tolerates_spaced_placeholders() {
        let host = MockHost::install().with_capabilities(&["net:127.0.0.1", "storage", "secrets"]);
        host.set_setting("translateNativeHoverDocs", "true");
        host.set_setting("primaryLanguage", "\"zh-CN\"");
        host.set_setting("engine", "\"openai\"");
        host.set_setting("openaiBaseUrl", "\"http://127.0.0.1:18453/v1\"");
        host.on_fetch(|_| {
            Ok(HttpResponse {
                status: 200,
                headers: vec![],
                body: br#"{"choices":[{"message":{"content":"\u8fd4\u56de\u5b57\u7b26 [[ TT_0 ]] \u503c"}}]}"#
                    .to_vec(),
            })
        });

        let mut p = TranslationPlugin::default();
        let zh_doc = doc("java", "```java\nvoid run()\n```\n\n根据当前用户配置执行异步初始化任务。");
        assert!(p.append_hover(&zh_doc).is_none());
        assert_eq!(host.requests().len(), 0);

        let en_doc = doc("java", "Returns the `中` value.");
        assert_eq!(p.append_hover(&en_doc).as_deref(), Some("返回字符 `中` 值"));
        assert_eq!(host.requests().len(), 1);

        let d2 = doc("java", "Uses `foo()` and `bar()`.");
        let p2 = Prepared::new(&d2).unwrap();
        assert_eq!(
            p2.restore("使用 [[ TT_0 ]] 和 [[TT_1]]。").as_deref(),
            Some("使用 `foo()` 和 `bar()`。")
        );
        let d3 = doc("java", "Uses `foo()`.");
        assert!(
            Prepared::new(&d3)
                .unwrap()
                .restore("使用 [[ TT_0 ]] 和 [[ TT_0 ]]")
                .is_none()
        );
        assert!(Prepared::new(&d3).unwrap().restore("使用 [[ TT_1 ]]").is_none());
    }
}
