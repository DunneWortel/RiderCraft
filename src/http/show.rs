//! Answers as text to read.

use super::Answer;

/// What the editor colours an answer as.
pub fn language(answer: &Answer) -> &'static str {
    let kind = answer.header("Content-Type").unwrap_or_default().to_lowercase();
    let start = answer.body.iter().copied().find(|byte| !byte.is_ascii_whitespace());
    match start {
        _ if kind.contains("json") => "json",
        _ if kind.contains("html") || kind.contains("xml") => "html",
        Some(b'{' | b'[') if kind.is_empty() => "json",
        _ => "text",
    }
}

/// The body, with JSON and XML laid out over lines.
pub fn formatted(answer: &Answer) -> String {
    let Ok(text) = std::str::from_utf8(&answer.body) else {
        let kind = answer.header("Content-Type").unwrap_or("unknown kind");
        return format!("{} of {kind}, which is not text", size(answer.body.len()));
    };
    let text = text.trim_start_matches('\u{feff}').replace("\r\n", "\n");
    match language(answer) {
        "json" if serde_json::from_str::<serde::de::IgnoredAny>(&text).is_ok() => json(&text),
        "html" if answer.header("Content-Type").is_some_and(|kind| kind.contains("xml")) => xml(&text).unwrap_or(text),
        _ => text,
    }
}

pub fn size(bytes: usize) -> String {
    match bytes {
        0..1024 => format!("{bytes} B"),
        1024..1_048_576 => format!("{:.1} kB", bytes as f64 / 1024.),
        _ => format!("{:.1} MB", bytes as f64 / 1_048_576.),
    }
}

/// Lays valid JSON out. Its values stay as they are written, also numbers that are too long for us.
fn json(text: &str) -> String {
    let (mut out, mut deep, mut quoted, mut escaped) = (String::new(), 0usize, false, false);
    let line = |out: &mut String, deep: usize| {
        out.push('\n');
        out.extend(std::iter::repeat_n("  ", deep));
    };
    let mut rest = text.chars().peekable();
    while let Some(c) = rest.next() {
        if quoted {
            out.push(c);
            (quoted, escaped) = (escaped || c != '"', !escaped && c == '\\');
            continue;
        }
        match c {
            ' ' | '\n' | '\r' | '\t' => {}
            '{' | '[' => {
                out.push(c);
                while rest.next_if(|c| c.is_ascii_whitespace()).is_some() {}
                match rest.next_if(|c| matches!(c, '}' | ']')) {
                    Some(end) => out.push(end),
                    None => {
                        deep += 1;
                        line(&mut out, deep);
                    }
                }
            }
            '}' | ']' => {
                deep = deep.saturating_sub(1);
                line(&mut out, deep);
                out.push(c);
            }
            ',' => {
                out.push(c);
                line(&mut out, deep);
            }
            ':' => out.push_str(": "),
            _ => {
                quoted = c == '"';
                out.push(c);
            }
        }
    }
    out
}

/// Lays XML out, unless text stands beside elements in it, or it is already on several lines.
fn xml(text: &str) -> Option<String> {
    if text.trim().contains('\n') {
        return None;
    }
    let read = roxmltree::Document::parse(text).ok()?;
    let mixed = read.descendants().any(|node| {
        let parts = || node.children();
        parts().any(|part| part.is_text() && !part.text().unwrap_or_default().trim().is_empty())
            && parts().any(|part| part.is_element())
    });
    if mixed {
        return None;
    }
    fn put(text: &str, node: roxmltree::Node, deep: usize, out: &mut String) {
        let mut line = |part: &str, deep: usize| {
            out.extend(std::iter::repeat_n("  ", deep));
            out.push_str(part);
            out.push('\n');
        };
        let whole = &text[node.range()];
        if !node.children().any(|part| part.is_element()) {
            return line(whole.trim(), deep);
        }
        let first = node.first_child().map_or(node.range().start, |part| part.range().start);
        let last = node.last_child().map_or(first, |part| part.range().end);
        line(text[node.range().start..first].trim(), deep);
        for part in node.children().filter(|part| !part.is_text()) {
            put(text, part, deep + 1, out);
        }
        out.extend(std::iter::repeat_n("  ", deep));
        out.push_str(text[last..node.range().end].trim());
        out.push('\n');
    }
    let root = read.root_element();
    let mut out = String::new();
    let head = text[..root.range().start].trim();
    if !head.is_empty() {
        out.push_str(head);
        out.push('\n');
    }
    put(text, root, 0, &mut out);
    Some(out.trim_end().to_string())
}

#[cfg(test)]
mod tests {
    use super::{formatted, size};
    use crate::http::Answer;

    fn shown(kind: &str, body: &str) -> String {
        let headers = vec![("content-type".to_string(), kind.to_string())];
        formatted(&Answer { headers, body: body.as_bytes().to_vec(), ..Answer::default() })
    }

    #[test]
    fn lays_answers_out() {
        assert_eq!(
            shown("application/json", r#"{"a":[1,12345678901234567890123.10],"b\"{":"x, y",  "c":{ },"d":[]}"#),
            "{\n  \"a\": [\n    1,\n    12345678901234567890123.10\n  ],\n  \"b\\\"{\": \"x, y\",\n  \"c\": {},\n  \"d\": []\n}"
        );
        assert_eq!(shown("application/json", "{oops"), "{oops");
        assert_eq!(
            shown("application/xml", "<?xml version=\"1.0\"?><a x=\"1\"><b>t</b><c/></a>"),
            "<?xml version=\"1.0\"?>\n<a x=\"1\">\n  <b>t</b>\n  <c/>\n</a>"
        );
        assert_eq!(shown("text/xml", "<a>x<b/></a>"), "<a>x<b/></a>");
        assert_eq!(shown("text/plain", "a\r\nb"), "a\nb");
        let odd = Answer { body: vec![0xff, 0xfe, 0], ..Answer::default() };
        assert_eq!(formatted(&odd), "3 B of unknown kind, which is not text");
        assert_eq!((size(2048), size(3 * 1_048_576)), ("2.0 kB".into(), "3.0 MB".into()));
    }
}
