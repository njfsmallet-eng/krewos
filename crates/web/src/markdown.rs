//! Agent replies are Markdown: render them as HTML that is safe to inline in the stream.
//!
//! Raw HTML in the source is shown as text, never injected. Links keep only `http`, `https`,
//! `mailto` or relative targets. Images become plain links, so a reply cannot make the browser
//! fetch a remote URL on its own.

use pulldown_cmark::{CowStr, Event, LinkType, Options, Parser, Tag, TagEnd, html};

/// URL schemes a rendered link may point to; schemeless (relative) targets are always allowed.
const SAFE_SCHEMES: &[&str] = &["http", "https", "mailto"];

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
    let events = Parser::new_ext(source, options).filter_map(|event| sanitize(event, &mut links));
    let mut out = String::with_capacity(source.len().saturating_mul(3) / 2);
    html::push_html(&mut out, events);
    out
}

/// What an opened link or image renders as, so its closing event can match.
enum Opened {
    Link,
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
            let nested = links.iter().any(|opened| matches!(opened, Opened::Link));
            if nested {
                links.push(Opened::Dropped);
                return None;
            }
            open(links, link_type, dest_url, title, id)
        }
        Event::End(TagEnd::Link | TagEnd::Image) => match links.pop() {
            Some(Opened::Link) => Some(Event::End(TagEnd::Link)),
            Some(Opened::Dropped) | None => None,
        },
        other => Some(other),
    }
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
        assert!(html.contains("<table>"), "{html}");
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
            html.contains("<a href=\"https://example.com/a?b\">docs</a>"),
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
            html.contains("<a href=\"https://example.com/c.png\">chart</a>"),
            "{html}"
        );
    }

    #[test]
    fn image_inside_link_does_not_nest_anchors() {
        let html = render_markdown("[![alt](https://e.com/i.png)](https://e.com)");
        assert_eq!(html, "<p><a href=\"https://e.com\">alt</a></p>\n");
    }
}
