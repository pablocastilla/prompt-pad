use regex::{Captures, Regex};
use std::sync::OnceLock;

/// Escapes HTML special characters so untrusted text is safe inside HTML tags.
pub fn escape_html(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

struct InlineRegexes {
    code: Regex,
    bold: Regex,
    em_star: Regex,
    em_under: Regex,
    link: Regex,
    autolink: Regex,
}

fn inline_regexes() -> &'static InlineRegexes {
    static RE: OnceLock<InlineRegexes> = OnceLock::new();
    RE.get_or_init(|| InlineRegexes {
        code: Regex::new(r"`([^`]+)`").unwrap(),
        bold: Regex::new(r"\*\*([^*]+)\*\*").unwrap(),
        em_star: Regex::new(r"(^|[\s(])\*([^*\s][^*]*)\*").unwrap(),
        em_under: Regex::new(r"(^|[\s(])_([^_\s][^_]*)_").unwrap(),
        link: Regex::new(r"\[([^\]]+)\]\(([^)\s]+)\)").unwrap(),
        autolink: Regex::new(r#"(^|[\s(])((?:https?://)[^\s<>"')]+[^\s<>"').,;:!?)])"#).unwrap(),
    })
}

struct BlockRegexes {
    fence_open: Regex,
    fence_close: Regex,
    heading: Regex,
    hr: Regex,
    ul_item: Regex,
    ol_item: Regex,
    ol_start: Regex,
    structural: Regex,
    newline: Regex,
}

fn block_regexes() -> &'static BlockRegexes {
    static RE: OnceLock<BlockRegexes> = OnceLock::new();
    RE.get_or_init(|| BlockRegexes {
        fence_open: Regex::new(r"^\s*```(\w*)\s*$").unwrap(),
        fence_close: Regex::new(r"^\s*```\s*$").unwrap(),
        heading: Regex::new(r"^(#{1,6})\s+(.*)$").unwrap(),
        hr: Regex::new(r"^\s*(?:[-*_]\s*){3,}$").unwrap(),
        ul_item: Regex::new(r"^\s*[-*+]\s+(.*)$").unwrap(),
        ol_item: Regex::new(r"^\s*\d+[.)]\s+(.*)$").unwrap(),
        ol_start: Regex::new(r"^\s*(\d+)[.)]\s").unwrap(),
        structural: Regex::new(r"^(\s*```|#{1,6}\s|>\s?|\s*[-*+]\s+|\s*\d+[.)]\s)").unwrap(),
        newline: Regex::new(r"\r\n?").unwrap(),
    })
}

fn render_inline(text: &str) -> String {
    let re = inline_regexes();
    let mut out = escape_html(text);

    for _ in 0..6 {
        let mut changed = false;

        let next = re
            .code
            .replace_all(&out, |c: &Captures| format!("<code>{}</code>", &c[1]));
        if next != out {
            out = next.into_owned();
            changed = true;
        }

        let next = re
            .bold
            .replace_all(&out, |c: &Captures| format!("<strong>{}</strong>", &c[1]));
        if next != out {
            out = next.into_owned();
            changed = true;
        }

        let next = re
            .em_star
            .replace_all(&out, |c: &Captures| format!("{}<em>{}</em>", &c[1], &c[2]));
        if next != out {
            out = next.into_owned();
            changed = true;
        }

        let next = re
            .em_under
            .replace_all(&out, |c: &Captures| format!("{}<em>{}</em>", &c[1], &c[2]));
        if next != out {
            out = next.into_owned();
            changed = true;
        }

        let next = re.link.replace_all(&out, |c: &Captures| {
            format!(
                r#"<a href="{}" target="_blank" rel="noreferrer noopener">{}</a>"#,
                &c[2], &c[1]
            )
        });
        if next != out {
            out = next.into_owned();
            changed = true;
        }

        if !changed {
            break;
        }
    }

    re.autolink
        .replace_all(&out, |c: &Captures| {
            format!(
                r#"{}<a href="{}" target="_blank" rel="noreferrer noopener">{}</a>"#,
                &c[1], &c[2], &c[2]
            )
        })
        .into_owned()
}

/// Renders a markdown transcript chunk to HTML using a small safe whitelist of tags.
pub fn render_markdown(source: &str) -> String {
    let re = block_regexes();
    let normalized = re.newline.replace_all(source, "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();
    let mut html: Vec<String> = Vec::new();
    let mut index = 0;

    while index < lines.len() {
        let line = lines[index];

        if re.fence_open.is_match(line) {
            index += 1;
            let mut code = Vec::new();
            while index < lines.len() && !re.fence_close.is_match(lines[index]) {
                code.push(lines[index]);
                index += 1;
            }
            index += 1; // consume closing fence when present
            html.push(format!("<pre><code>{}</code></pre>", escape_html(&code.join("\n"))));
            continue;
        }

        if let Some(caps) = re.heading.captures(line) {
            let level = caps[1].len();
            html.push(format!("<h{level}>{}</h{level}>", render_inline(&caps[2])));
            index += 1;
            continue;
        }

        if re.hr.is_match(line) {
            html.push("<hr>".to_string());
            index += 1;
            continue;
        }

        if line.starts_with('>') {
            let mut body = Vec::new();
            while index < lines.len() && lines[index].starts_with('>') {
                let stripped = lines[index]
                    .strip_prefix("> ")
                    .or_else(|| lines[index].strip_prefix('>'))
                    .unwrap_or(lines[index]);
                body.push(stripped);
                index += 1;
            }
            html.push(format!("<blockquote>{}</blockquote>", render_inline(&body.join(" "))));
            continue;
        }

        if re.ul_item.is_match(line) {
            let mut items = Vec::new();
            while index < lines.len() {
                if let Some(caps) = re.ul_item.captures(lines[index]) {
                    items.push(format!("<li>{}</li>", render_inline(&caps[1])));
                    index += 1;
                } else {
                    break;
                }
            }
            html.push(format!("<ul>{}</ul>", items.join("")));
            continue;
        }

        if let Some(start_caps) = re.ol_start.captures(line) {
            let start = start_caps[1].parse::<usize>().unwrap_or(1);
            let mut items = Vec::new();
            while index < lines.len() {
                if let Some(caps) = re.ol_item.captures(lines[index]) {
                    items.push(format!("<li>{}</li>", render_inline(&caps[1])));
                    index += 1;
                } else {
                    break;
                }
            }
            html.push(format!(r#"<ol start="{start}">{}</ol>"#, items.join("")));
            continue;
        }

        if line.trim().is_empty() {
            index += 1;
            continue;
        }

        let mut paragraph = Vec::new();
        while index < lines.len()
            && !lines[index].trim().is_empty()
            && !re.structural.is_match(lines[index])
        {
            paragraph.push(lines[index]);
            index += 1;
        }
        html.push(format!("<p>{}</p>", render_inline(&paragraph.join("\n"))));
    }

    html.join("")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_html_in_paragraphs_and_code() {
        let out = render_markdown("<script>alert('xss')</script> & \"quote\"");
        assert_eq!(
            out,
            "<p>&lt;script&gt;alert(&#39;xss&#39;)&lt;/script&gt; &amp; &quot;quote&quot;</p>"
        );
    }

    #[test]
    fn renders_nested_inline_and_links() {
        let out = render_markdown("**bold _italic_** and `code` and [link](https://example.com) and https://foo.bar/baz.");
        assert_eq!(
            out,
            r#"<p><strong>bold <em>italic</em></strong> and <code>code</code> and <a href="https://example.com" target="_blank" rel="noreferrer noopener">link</a> and <a href="https://foo.bar/baz" target="_blank" rel="noreferrer noopener">https://foo.bar/baz</a>.</p>"#
        );
    }

    #[test]
    fn renders_headings_lists_quotes_hr_and_fences() {
        let src = "# Title\r\n\r\n> quote 1\r\n> quote 2\r\n\r\n- a\r\n- b\r\n\r\n3. c\r\n4. d\r\n\r\n---\r\n\r\n```rust\nlet x = 1 < 2;\n```";
        let out = render_markdown(src);
        assert_eq!(
            out,
            r#"<h1>Title</h1><blockquote>quote 1 quote 2</blockquote><ul><li>a</li><li>b</li></ul><ol start="3"><li>c</li><li>d</li></ol><hr><pre><code>let x = 1 &lt; 2;</code></pre>"#
        );
    }

    #[test]
    fn handles_dollar_signs_in_inline_code_without_capture_expansion() {
        let out = render_markdown("Run `$1` and `$$`");
        assert_eq!(out, "<p>Run <code>$1</code> and <code>$$</code></p>");
    }
}
