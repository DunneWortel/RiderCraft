//! Numbers and strings, with what may be in the holes of a string.

use anyhow::{Context as _, Result, ensure};
use tree_sitter::Node;

use super::{Eval, named};
use crate::{
    number,
    show::decimal_parts,
    units::{Ty, prim::*},
    values::Val,
};

impl Eval<'_> {
    pub(super) fn number(&mut self, text: &str) -> Result<Val> {
        if let Some(digits) = text.strip_suffix(['m', 'M']) {
            let (low, high, scale) = decimal_parts(digits).with_context(|| format!("not a number: {text}"))?;
            let ty = self.engine.units.find_ty("System.Decimal", Vec::new())?;
            let vals = vec![Val::int((scale << 16) as i32), Val::bits(U4, high as u64), Val::bits(U8, low)];
            return Ok(self.engine.structure(&ty, vals));
        }
        let (kind, bits) = number::literal(text)?;
        Ok(Val::bits(kind, bits))
    }

    /// A string, or its bytes if it ends in `u8`.
    pub(super) fn string(&mut self, node: Node) -> Result<Val> {
        let text = self.text(node);
        let plain = text.strip_suffix("u8").or(text.strip_suffix("U8"));
        let value = literal(plain.unwrap_or(text))?;
        if plain.is_none() {
            return Ok(Val::text(&value));
        }
        let bytes = value.bytes().map(|byte| Val::bits(U1, byte as u64)).collect();
        self.engine.array_of(&Ty::Prim(U1), bytes)
    }

    pub(super) fn interpolated(&mut self, node: Node) -> Result<Val> {
        let text = self.text(node);
        let start = text.split('"').next().unwrap_or_default();
        let (verbatim, raw) = (start.contains('@'), text[start.len()..].starts_with("\"\"\""));
        let parts = named(node);
        let last = parts.iter().rposition(|part| part.kind() == "string_content");
        let indent = last.map(|last| self.text(parts[last])).filter(|_| raw).and_then(indentation);
        let mut out = String::new();
        for (at, part) in parts.iter().enumerate() {
            match part.kind() {
                "interpolation" => out += &self.hole(*part)?,
                "string_content" if raw => {
                    let mut text = self.text(*part).replace("\r\n", "\n");
                    if let Some(indent) = indent {
                        if Some(at) == last {
                            text.truncate(text.len() - indent.len() - 1);
                        }
                        text = text.replace(&format!("\n{indent}"), "\n");
                    }
                    out += &text;
                }
                "string_content" => {
                    let text = self.text(*part).replace("{{", "{").replace("}}", "}");
                    out += &if verbatim { text.replace("\"\"", "\"") } else { text };
                }
                "escape_sequence" => out += &unescape(self.text(*part)),
                _ => {}
            }
        }
        // A raw string of several lines begins on the second one.
        Ok(Val::text(if indent.is_some() { out.strip_prefix('\n').unwrap_or(&out) } else { &out }))
    }

    /// `{value,width:format}`
    fn hole(&mut self, node: Node) -> Result<String> {
        let inner = named(node);
        let of = inner.iter().find(|n| !n.kind().starts_with("interpolation_"));
        let val = self.val(*of.context("an empty hole")?)?;
        let val = self.inner(&val).unwrap_or(Val::null());
        let clause = |kind: &str| inner.iter().find(|n| n.kind() == kind);
        let text = match clause("interpolation_format_clause") {
            Some(format) if self.takes_format(&val) => {
                let format = Val::text(self.text(*format).trim_start_matches(':'));
                let text = self.engine.call_with_name(&val, "ToString", &[format])?;
                text.as_text().unwrap_or_default()
            }
            _ => self.engine.text_of(&val)?,
        };
        let width = match clause("interpolation_alignment_clause") {
            Some(clause) => self.val(self.first(*clause)?)?.as_int().unwrap_or(0),
            None => 0,
        };
        let size = width.unsigned_abs() as usize;
        ensure!(size < 10_000, "the hole is too wide");
        Ok(if width < 0 { format!("{text:<size$}") } else { format!("{text:>size$}") })
    }

    /// Other types ignore a format.
    fn takes_format(&self, val: &Val) -> bool {
        let methods = self.engine.all_methods(&val.ty, "ToString");
        !val.is_null() && methods.iter().any(|method| method.signature.params == [Ty::Prim(STRING)])
    }
}

/// What a literal says, without its quotes.
pub(super) fn literal(text: &str) -> Result<String> {
    if let Some(verbatim) = text.strip_prefix("@\"").and_then(|text| text.strip_suffix('"')) {
        return Ok(verbatim.replace("\"\"", "\""));
    }
    if text.starts_with("\"\"\"") {
        let quotes = text.len() - text.trim_start_matches('"').len();
        let inner = text.get(quotes..text.len() - quotes).context("not a string")?.replace("\r\n", "\n");
        let Some(indent) = indentation(&inner) else { return Ok(inner) };
        let lines = &inner[..inner.len() - indent.len() - 1];
        let lines = lines.replace(&format!("\n{indent}"), "\n");
        return Ok(lines.strip_prefix('\n').unwrap_or(&lines).to_string());
    }
    Ok(unescape(text.get(1..text.len() - 1).context("not a string")?))
}

/// What comes before the closing quotes of a raw string of several lines.
fn indentation(text: &str) -> Option<&str> {
    let (_, last) = text.rsplit_once('\n')?;
    last.trim().is_empty().then_some(last)
}

fn unescape(text: &str) -> String {
    let mut out: Vec<u16> = Vec::new();
    let mut rest = text.chars().peekable();
    let mut push = |c: char| out.extend_from_slice(c.encode_utf16(&mut [0; 2]));
    while let Some(c) = rest.next() {
        if c != '\\' {
            push(c);
            continue;
        }
        let kind = rest.next().unwrap_or('\\');
        let most = match kind {
            'u' | 'x' => 4,
            'U' => 8,
            _ => 0,
        };
        let mut code = String::new();
        while code.len() < most && rest.peek().is_some_and(char::is_ascii_hexdigit) {
            code.extend(rest.next());
        }
        push(match kind {
            'u' | 'x' | 'U' => {
                char::from_u32(u32::from_str_radix(&code, 16).unwrap_or(0)).unwrap_or(char::REPLACEMENT_CHARACTER)
            }
            'n' => '\n',
            'r' => '\r',
            't' => '\t',
            '0' => '\0',
            'a' => '\x07',
            'b' => '\x08',
            'f' => '\x0C',
            'v' => '\x0B',
            'e' => '\x1B',
            c => c,
        });
    }
    String::from_utf16_lossy(&out)
}

#[cfg(test)]
mod tests {
    use super::{literal, unescape};

    #[test]
    fn escapes_are_read() {
        assert_eq!(unescape(r#"a\n\u0041\x41\"\\"#), "a\nAA\"\\");
    }

    #[test]
    fn strings_are_read_in_all_their_forms() {
        assert_eq!(literal(r#"@"a\""b""#).unwrap(), "a\\\"b");
        assert_eq!(literal(r#""""a "b" \n""""#).unwrap(), "a \"b\" \\n");
        assert_eq!(literal("\"\"\"\n    a\n      b\n\n    \"\"\"").unwrap(), "a\n  b\n");
    }
}
