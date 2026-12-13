//! Agent replies are Markdown: render them as HTML that is safe to inline in the stream.
//!
//! Raw HTML in the source is shown as text, never injected. Links keep only `http`, `https`,
//! `mailto` or relative targets. Images become plain links, so a reply cannot make the browser
//! fetch a remote URL on its own.

use pulldown_cmark::{CowStr, Event, LinkType, Options, Parser, Tag, TagEnd, html};

use crate::meridian::COPY_GLYPH;

/// URL schemes a rendered link may point to; schemeless (relative) targets are always allowed.
const SAFE_SCHEMES: &[&str] = &["http", "https", "mailto"];
const CODE_BLOCK_OPEN: &str = "<div class=\"markdown-code\">";
const CODE_BLOCK_COPY_PREFIX: &str = "<button type=\"button\" class=\"markdown-code__copy\" data-code-copy aria-label=\"Copy code\" title=\"Copy code\"><span class=\"meridian__glyph-slot\">";
const CODE_BLOCK_COPY_SUFFIX: &str = "</span></button></div>\n";

/// Render an agent reply's Markdown as sanitized HTML.
///
/// ```
/// use krewos_web::markdown::render_markdown;
///
/// assert_eq!(render_markdown("**hi** <b>"), "<p><strong>hi</strong> &lt;b&gt;</p>\n");
/// ```
pub fn render_markdown(source: &str) -> String {
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let mut links = Vec::new();
    let mut in_code_block = false;
    let events = Parser::new_ext(source, options)
        .flat_map(|event| match sanitize(event, &mut links) {
            Some(clean) => linkify_event(clean, &links, &mut in_code_block),
            None => Vec::new(),
        })
        .flat_map(wrap_table)
        .flat_map(wrap_code_block);
    let mut out = String::with_capacity(source.len().saturating_mul(3) / 2);
    html::push_html(&mut out, events);
    out
}

fn escape_html_attr(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            other => out.push(other),
        }
    }
    out
}

fn parse_local_dev_host_port_url(candidate: &str) -> Option<String> {
    let authority = candidate.split(['/', '?', '#']).next().unwrap_or("");
    let port_str = if let Some(rest) = authority.strip_prefix("[::1]:") {
        rest
    } else if let Some((host, port)) = authority.split_once(':') {
        if !(host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1") {
            return None;
        }
        port
    } else {
        return None;
    };
    if port_str.is_empty() || !port_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let port: u16 = port_str.parse().ok()?;
    if port == 0 {
        return None;
    }
    let full = format!("http://{candidate}");
    is_safe_url(&full).then_some(full)
}

/// If an inline code span contains a standalone safe HTTP(S) URL (or local dev `host:port`),
/// return the normalized target `href` so clicking the code chip opens it directly in Browser.
fn extract_inline_code_link_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        let after = trimmed
            .split_once("://")
            .map(|(_, rest)| rest)
            .unwrap_or("");
        let host = after.split(['/', '?', '#']).next().unwrap_or("");
        if !host.is_empty() && is_safe_url(trimmed) {
            return Some(trimmed.to_string());
        }
        return None;
    }
    parse_local_dev_host_port_url(trimmed)
}

fn is_url_boundary_before(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, '(' | '[' | '{' | '<' | '"' | '\'' | '«' | '—' | '–')
}

fn trim_trailing_url_punctuation(token: &str) -> &str {
    let mut open_paren = 0usize;
    let mut close_paren = 0usize;
    let mut open_bracket = 0usize;
    let mut close_bracket = 0usize;
    let mut open_brace = 0usize;
    let mut close_brace = 0usize;
    for ch in token.chars() {
        match ch {
            '(' => open_paren += 1,
            ')' => close_paren += 1,
            '[' => open_bracket += 1,
            ']' => close_bracket += 1,
            '{' => open_brace += 1,
            '}' => close_brace += 1,
            _ => {}
        }
    }
    let mut end = token.len();
    for ch in token.chars().rev() {
        let strip = match ch {
            '.' | ',' | ';' | ':' | '!' | '?' | '»' | '"' | '\'' | '…' => true,
            ')' if close_paren > open_paren => {
                close_paren -= 1;
                true
            }
            ']' if close_bracket > open_bracket => {
                close_bracket -= 1;
                true
            }
            '}' if close_brace > open_brace => {
                close_brace -= 1;
                true
            }
            _ => false,
        };
        if strip {
            end -= ch.len_utf8();
        } else {
            break;
        }
    }
    &token[..end]
}

fn find_next_bare_url(text: &str, from: usize) -> Option<(usize, usize, String)> {
    let bytes = text.as_bytes();
    let mut i = from;
    while i < bytes.len() {
        let tail = &text[i..];
        let boundary_ok = i == 0
            || text[..i]
                .chars()
                .next_back()
                .is_some_and(is_url_boundary_before);
        if boundary_ok {
            let is_http = tail
                .get(..7)
                .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
                || tail
                    .get(..8)
                    .is_some_and(|p| p.eq_ignore_ascii_case("https://"));
            let is_local = !is_http
                && (tail
                    .get(..10)
                    .is_some_and(|p| p.eq_ignore_ascii_case("localhost:"))
                    || tail.starts_with("127.0.0.1:")
                    || tail.starts_with("[::1]:"));
            if is_http || is_local {
                let raw_len = tail
                    .find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '\''))
                    .unwrap_or(tail.len());
                let raw_tok = &tail[..raw_len];
                let clean = trim_trailing_url_punctuation(raw_tok);
                let href = if is_http {
                    let after = clean.split_once("://").map(|(_, r)| r).unwrap_or("");
                    let host = after.split(['/', '?', '#']).next().unwrap_or("");
                    (!host.is_empty() && is_safe_url(clean)).then(|| clean.to_string())
                } else {
                    parse_local_dev_host_port_url(clean)
                };
                if let Some(target_url) = href {
                    return Some((i, i + clean.len(), target_url));
                }
                i += raw_len.max(1);
                continue;
            }
        }
        let step = tail.chars().next().map_or(1, char::len_utf8);
        i += step;
    }
    None
}

fn linkify_event<'a>(
    event: Event<'a>,
    links: &[Opened],
    in_code_block: &mut bool,
) -> Vec<Event<'a>> {
    match &event {
        Event::Start(Tag::CodeBlock(_)) => {
            *in_code_block = true;
            return vec![event];
        }
        Event::End(TagEnd::CodeBlock) => {
            *in_code_block = false;
            return vec![event];
        }
        _ => {}
    }
    let in_link = links
        .iter()
        .any(|opened| matches!(opened, Opened::Link | Opened::HtmlLink));
    if in_link || *in_code_block {
        return vec![event];
    }
    match event {
        Event::Code(raw) => {
            if let Some(href) = extract_inline_code_link_url(&raw) {
                let open_tag = format!(
                    "<a href=\"{}\" class=\"utterance__code-link\" rel=\"noopener noreferrer\">",
                    escape_html_attr(&href)
                );
                vec![
                    Event::Html(CowStr::Boxed(open_tag.into_boxed_str())),
                    Event::Code(raw),
                    Event::Html(CowStr::Borrowed("</a>")),
                ]
            } else {
                vec![Event::Code(raw)]
            }
        }
        Event::Text(raw) => {
            let mut cursor = 0usize;
            let mut out = Vec::new();
            while let Some((start, end, href)) = find_next_bare_url(&raw, cursor) {
                if start > cursor {
                    out.push(Event::Text(CowStr::Boxed(
                        raw[cursor..start].to_string().into_boxed_str(),
                    )));
                }
                let display = raw[start..end].to_string();
                let open_tag = format!(
                    "<a href=\"{}\" rel=\"noopener noreferrer\">",
                    escape_html_attr(&href)
                );
                out.push(Event::Html(CowStr::Boxed(open_tag.into_boxed_str())));
                out.push(Event::Text(CowStr::Boxed(display.into_boxed_str())));
                out.push(Event::Html(CowStr::Borrowed("</a>")));
                cursor = end;
            }
            if out.is_empty() {
                vec![Event::Text(raw)]
            } else {
                if cursor < raw.len() {
                    out.push(Event::Text(CowStr::Boxed(
                        raw[cursor..].to_string().into_boxed_str(),
                    )));
                }
                out
            }
        }
        other => vec![other],
    }
}

/// Wrap parsed Markdown tables in a scrollable container so `<table>` keeps `display: table`.
fn wrap_table<'a>(event: Event<'a>) -> impl Iterator<Item = Event<'a>> {
    let pair = match event {
        Event::Start(Tag::Table(_)) => [
            Some(Event::Html(CowStr::Borrowed(
                "<div class=\"markdown-table\">",
            ))),
            Some(event),
        ],
        Event::End(TagEnd::Table) => [Some(event), Some(Event::Html(CowStr::Borrowed("</div>\n")))],
        other => [Some(other), None],
    };
    pair.into_iter().flatten()
}

/// Wrap parsed Markdown code blocks in a positioned container carrying a discreet copy button.
fn wrap_code_block<'a>(event: Event<'a>) -> impl Iterator<Item = Event<'a>> {
    let emitted = match event {
        Event::Start(Tag::CodeBlock(_)) => [
            Some(Event::Html(CowStr::Borrowed(CODE_BLOCK_OPEN))),
            Some(event),
            None,
            None,
        ],
        Event::End(TagEnd::CodeBlock) => [
            Some(event),
            Some(Event::Html(CowStr::Borrowed(CODE_BLOCK_COPY_PREFIX))),
            Some(Event::Html(CowStr::Borrowed(COPY_GLYPH))),
            Some(Event::Html(CowStr::Borrowed(CODE_BLOCK_COPY_SUFFIX))),
        ],
        other => [Some(other), None, None, None],
    };
    emitted.into_iter().flatten()
}

/// What an opened link or image renders as, so its closing event can match.
enum Opened {
    Link,
    HtmlLink,
    Dropped,
}

fn sanitize<'a>(event: Event<'a>, links: &mut Vec<Opened>) -> Option<Event<'a>> {
    match event {
        Event::Html(raw) | Event::InlineHtml(raw) => Some(Event::Text(raw)),
        // Chat replies break lines where the agent did.
        Event::SoftBreak => Some(Event::HardBreak),
        Event::Start(Tag::Link {
            link_type,
            dest_url,
            title,
            id,
        }) => open(links, link_type, dest_url, title, id),
        Event::Start(Tag::Image {
            link_type,
            dest_url,
            title,
            id,
        }) => {
            let nested = links
                .iter()
                .any(|opened| matches!(opened, Opened::Link | Opened::HtmlLink));
            if nested {
                links.push(Opened::Dropped);
                return None;
            }
            open(links, link_type, dest_url, title, id)
        }
        Event::End(TagEnd::Link | TagEnd::Image) => match links.pop() {
            Some(Opened::Link) => Some(Event::End(TagEnd::Link)),
            Some(Opened::HtmlLink) => Some(Event::Html(CowStr::Borrowed("</a>"))),
            Some(Opened::Dropped) | None => None,
        },
        other => Some(other),
    }
}

fn is_external_http_url(url: &str) -> bool {
    let trimmed = url.trim();
    trimmed
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
        || trimmed
            .get(..8)
            .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
}

fn open<'a>(
    links: &mut Vec<Opened>,
    link_type: LinkType,
    dest_url: CowStr<'a>,
    title: CowStr<'a>,
    id: CowStr<'a>,
) -> Option<Event<'a>> {
    if !is_safe_url(&dest_url) {
        links.push(Opened::Dropped);
        return None;
    }
    if is_external_http_url(&dest_url) {
        links.push(Opened::HtmlLink);
        let tag = if title.is_empty() {
            format!(
                "<a href=\"{}\" rel=\"noopener noreferrer\">",
                escape_html_attr(&dest_url)
            )
        } else {
            format!(
                "<a href=\"{}\" title=\"{}\" rel=\"noopener noreferrer\">",
                escape_html_attr(&dest_url),
                escape_html_attr(&title)
            )
        };
        return Some(Event::Html(CowStr::Boxed(tag.into_boxed_str())));
    }
    links.push(Opened::Link);
    Some(Event::Start(Tag::Link {
        link_type,
        dest_url,
        title,
        id,
    }))
}

/// Whether `url` is relative (single-slash or path-relative) or uses one of [`SAFE_SCHEMES`].
fn is_safe_url(url: &str) -> bool {
    let url = url.trim();
    if url.is_empty() || url.chars().any(char::is_control) {
        return false;
    }
    if url.starts_with("//")
        || url.starts_with('\\')
        || url
            .get(..3)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("%5c"))
    {
        return false;
    }
    let scheme_end = url.find([':', '/', '?', '#']);
    match scheme_end {
        Some(at) if url[at..].starts_with(':') => {
            let scheme = &url[..at];
            SAFE_SCHEMES
                .iter()
                .any(|safe| safe.eq_ignore_ascii_case(scheme))
        }
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_common_blocks() {
        let html = render_markdown(
            "## Title\n\n1. one\n2. *two*\n\n> quoted\n\n| a | b |\n|---|---|\n| 1 | 2 |",
        );
        assert!(html.contains("<h2>Title</h2>"), "{html}");
        assert!(
            html.contains("<ol>\n<li>one</li>\n<li><em>two</em></li>"),
            "{html}"
        );
        assert!(html.contains("<blockquote>"), "{html}");
        assert!(
            html.contains("<div class=\"markdown-table\"><table>"),
            "{html}"
        );
        assert!(html.contains("</table>\n</div>"), "{html}");
    }

    #[test]
    fn raw_html_tables_stay_escaped_without_table_wrapper() {
        let html = render_markdown("<table><tr><td>raw</td></tr></table>");
        assert!(!html.contains("markdown-table"), "{html}");
        assert!(!html.contains("<table>"), "{html}");
        assert!(html.contains("&lt;table&gt;"), "{html}");
    }

    #[test]
    fn fenced_and_indented_code_blocks_wrap_with_copy_button() {
        let html = render_markdown(
            "Inline `code` stays inline.\n\n```bash\nkubectl get pods\n```\n\n```\nplain block\n```\n\n    indented()\n",
        );
        assert!(
            html.contains("<p>Inline <code>code</code> stays inline.</p>"),
            "{html}"
        );
        assert_eq!(
            html.matches("<div class=\"markdown-code\">\n<pre>").count(),
            3,
            "all three code blocks (fenced with lang, fenced plain, indented) must be wrapped: {html}"
        );
        assert_eq!(
            html.matches("data-code-copy").count(),
            3,
            "each code block must include a copy button: {html}"
        );
        assert!(
            html.contains(
                "<div class=\"markdown-code\">\n<pre><code class=\"language-bash\">kubectl get pods\n</code></pre>"
            ),
            "{html}"
        );
        assert!(
            html.contains(
                "type=\"button\" class=\"markdown-code__copy\" data-code-copy aria-label=\"Copy code\" title=\"Copy code\""
            ),
            "{html}"
        );
        assert!(
            html.contains("class=\"meridian__glyph meridian__glyph--copy\""),
            "{html}"
        );
        assert!(
            html.contains("glyph__sheet") && html.contains("glyph__check"),
            "{html}"
        );
    }

    #[test]
    fn raw_html_pre_stays_escaped_without_code_wrapper() {
        let html = render_markdown("<pre><code>raw</code></pre>");
        assert!(!html.contains("markdown-code"), "{html}");
        assert!(!html.contains("data-code-copy"), "{html}");
        assert!(!html.contains("<pre>"), "{html}");
        assert!(html.contains("&lt;pre&gt;"), "{html}");
    }

    #[test]
    fn single_newlines_break_lines() {
        assert_eq!(render_markdown("one\ntwo"), "<p>one<br />\ntwo</p>\n");
    }

    #[test]
    fn raw_html_blocks_and_inline_are_escaped() {
        let html = render_markdown("<div onclick=\"x()\">a</div>\n\ntext <img src=x onerror=y>");
        assert!(!html.contains("<div"), "{html}");
        assert!(!html.contains("<img"), "{html}");
        assert!(html.contains("&lt;div onclick="), "{html}");
        assert!(html.contains("&lt;img src=x onerror=y&gt;"), "{html}");
    }

    #[test]
    fn safe_links_are_kept() {
        let html =
            render_markdown("[docs](https://example.com/a?b) [rel](/x) [mail](mailto:a@b.c)");
        assert!(
            html.contains(
                "<a href=\"https://example.com/a?b\" rel=\"noopener noreferrer\">docs</a>"
            ),
            "{html}"
        );
        assert!(html.contains("<a href=\"/x\">rel</a>"), "{html}");
        assert!(html.contains("<a href=\"mailto:a@b.c\">mail</a>"), "{html}");
    }

    #[test]
    fn unsafe_link_schemes_keep_only_their_text() {
        let html = render_markdown(
            "[x](javascript:alert(1)) [y]( JavaScript:alert(1)) <data:text/html,hi>",
        );
        assert!(!html.contains("<a"), "{html}");
        assert!(html.contains("x"), "{html}");
        assert!(html.contains("y"), "{html}");
    }

    #[test]
    fn protocol_relative_and_control_char_urls_are_rejected() {
        let html = render_markdown(
            "[net](//evil.example/p) [win](\\\\evil.example\\p) [ctl](https://example.com/\x07bad) [tab](java\tscript:alert(1))",
        );
        assert!(!html.contains("<a"), "{html}");
        assert!(html.contains("net"), "{html}");
        assert!(html.contains("win"), "{html}");
        assert!(html.contains("ctl"), "{html}");
    }

    #[test]
    fn images_become_links_and_never_load() {
        let html = render_markdown("![chart](https://example.com/c.png)");
        assert!(!html.contains("<img"), "{html}");
        assert!(
            html.contains(
                "<a href=\"https://example.com/c.png\" rel=\"noopener noreferrer\">chart</a>"
            ),
            "{html}"
        );
    }

    #[test]
    fn image_inside_link_does_not_nest_anchors() {
        let html = render_markdown("[![alt](https://e.com/i.png)](https://e.com)");
        assert_eq!(
            html,
            "<p><a href=\"https://e.com\" rel=\"noopener noreferrer\">alt</a></p>\n"
        );
    }

    #[test]
    fn inline_code_urls_and_bare_urls_become_clickable_without_affecting_code_blocks() {
        let html = render_markdown(
            "La webapp est lancée sur `http://localhost:8000` et aussi sur `127.0.0.1:8000/demo`.\n\
             Voir aussi http://localhost:5173/app, (https://docs.rs/axum) et localhost:4000.\n\
             Reste code : `NOTES.md`, `foo:8000`, `127.0.0.1`.\n\n\
             ```bash\ncurl http://localhost:8000\n```",
        );
        assert!(
            html.contains(
                "<a href=\"http://localhost:8000\" class=\"utterance__code-link\" rel=\"noopener noreferrer\"><code>http://localhost:8000</code></a>"
            ),
            "{html}"
        );
        assert!(
            html.contains(
                "<a href=\"http://127.0.0.1:8000/demo\" class=\"utterance__code-link\" rel=\"noopener noreferrer\"><code>127.0.0.1:8000/demo</code></a>"
            ),
            "{html}"
        );
        assert!(
            html.contains("<a href=\"http://localhost:5173/app\" rel=\"noopener noreferrer\">http://localhost:5173/app</a>,"),
            "{html}"
        );
        assert!(
            html.contains("(<a href=\"https://docs.rs/axum\" rel=\"noopener noreferrer\">https://docs.rs/axum</a>)"),
            "{html}"
        );
        assert!(
            html.contains(
                "<a href=\"http://localhost:4000\" rel=\"noopener noreferrer\">localhost:4000</a>."
            ),
            "{html}"
        );
        assert!(
            html.contains("<code>NOTES.md</code>, <code>foo:8000</code>, <code>127.0.0.1</code>."),
            "non-URL inline code must stay plain code: {html}"
        );
        assert!(
            html.contains("<code class=\"language-bash\">curl http://localhost:8000\n</code>"),
            "fenced code blocks must never be linkified: {html}"
        );
        let nested = render_markdown("[`http://localhost:8000`](http://localhost:8000)");
        assert_eq!(
            nested.matches("<a ").count(),
            1,
            "inline code already inside a link must never nest anchors: {nested}"
        );
    }
}
