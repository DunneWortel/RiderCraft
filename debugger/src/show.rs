//! Values as text, and what is inside them, in the way C# would say it.

use anyhow::Result;

use crate::{
    engine::Engine,
    metadata::Reader,
    units::{Field, Ty, made, prim::*},
    values::{Kind, Val},
};

/// Something with a value that is shown under a name.
#[derive(Clone)]
pub struct Entry {
    pub name: String,
    pub val: Result<Val, String>,
    /// C# that gives the value again.
    pub path: String,
    pub what: What,
}

#[derive(Clone, PartialEq)]
pub enum What {
    Value,
    /// The value without its own way of showing itself.
    Raw,
    Statics(Ty),
}

/// Attributes that say how a type wants to be shown.
struct Display {
    value: String,
    name: Option<String>,
}

/// How many items of a collection are listed.
const MAX_ITEMS: u32 = 10_000;

/// Types whose own text says more than their fields.
const TOLD: [&str; 12] = [
    "System.DateTime",
    "System.DateTimeOffset",
    "System.DateOnly",
    "System.TimeOnly",
    "System.TimeSpan",
    "System.Guid",
    "System.Version",
    "System.Uri",
    "System.Half",
    "System.Int128",
    "System.UInt128",
    "System.Numerics.BigInteger",
];

impl Engine {
    /// The text for a value.
    pub fn show(&mut self, val: &Val) -> String {
        if let Some(text) = self.show_plain(val) {
            return text;
        }
        if let Some(display) = self.display(&val.ty) {
            return self.fill_display(&display.value, val, false);
        }
        let name = self.units.full_name(&val.ty);
        if let (Kind::Struct(fields), true) = (&val.kind, name.starts_with("System.ValueTuple`")) {
            let parts: Vec<String> = fields.iter().map(|(_, part)| self.show_inner(part)).collect();
            return format!("({})", parts.join(", "));
        }
        if TOLD.contains(&name.as_str())
            && let Ok(text) = self.call_named(val, "ToString", &[])
            && let Some(text) = text.as_text()
        {
            return text;
        }
        format!("{{{}}}", self.units.name(&val.ty))
    }

    /// The text of values that need no thought.
    fn show_plain(&self, val: &Val) -> Option<String> {
        Some(match (&val.kind, &val.ty) {
            (Kind::Void, _) => "void".into(),
            (Kind::Null, _) => "null".into(),
            (Kind::Text(text, _), _) => quoted(&String::from_utf16_lossy(text)),
            (Kind::Bits(bits), Ty::Prim(CHAR)) => {
                let c = char::from_u32(*bits as u32).unwrap_or(char::REPLACEMENT_CHARACTER);
                match c {
                    '\'' => "'\\''".into(),
                    '"' => "'\"'".into(),
                    c => format!("'{}'", escaped(c)),
                }
            }
            (Kind::Bits(bits), Ty::Prim(kind)) => number(*kind, *bits),
            (Kind::Bits(bits), Ty::Pointer(_) | Ty::Function) => format!("0x{bits:016x}"),
            (Kind::Bits(bits), ty) => self.enum_text(ty, *bits),
            (Kind::Object(_), Ty::Array(of, _)) => {
                let (_, sizes, _) = self.array(val).ok()?;
                let sizes = sizes.iter().map(u32::to_string).collect::<Vec<_>>().join(", ");
                // The sizes go before the brackets of what is in it.
                let mut inner = &**of;
                while let Ty::Array(of, _) = inner {
                    inner = of;
                }
                let (inner, of) = (self.units.name(inner), self.units.name(of));
                format!("{inner}[{sizes}]{}", &of[inner.len()..])
            }
            (Kind::Struct(fields), ty) => match self.units.full_name(ty).as_str() {
                "System.Nullable`1" => match self.nullable_value(val).ok()? {
                    Some(inner) => return self.show_plain(&inner),
                    None => "null".into(),
                },
                "System.Decimal" => {
                    let bits = |at: usize| fields.get(at).and_then(|(_, val)| val.as_bits());
                    decimal(bits(0)? as u32, bits(1)? as u32, bits(2)?)
                }
                _ => return None,
            },
            _ => return None,
        })
    }

    fn enum_text(&self, ty: &Ty, bits: u64) -> String {
        let values = self.units.enum_values(ty);
        if let Some((name, _)) = values.iter().find(|(_, value)| *value == bits) {
            return name.clone();
        }
        let flags = self.units.attributes(ty).iter().any(|(name, _)| name == "System.FlagsAttribute");
        let (mut left, mut names) = (bits, Vec::new());
        for (name, value) in values.iter().rev().filter(|(_, value)| flags && *value != 0) {
            if left & value == *value {
                left &= !value;
                names.push(name.as_str());
            }
        }
        if left != 0 || names.is_empty() {
            return number(self.units.underlying(ty).unwrap_or(I4), bits);
        }
        names.reverse();
        names.join(" | ")
    }

    /// A value as `ToString` and `$"{…}"` would give it.
    pub fn text_of(&mut self, val: &Val) -> Result<String> {
        Ok(match (&val.kind, &val.ty) {
            (Kind::Null, _) => String::new(),
            (Kind::Text(text, _), _) => String::from_utf16_lossy(text),
            (Kind::Bits(bits), Ty::Prim(CHAR)) => {
                char::from_u32(*bits as u32).unwrap_or(char::REPLACEMENT_CHARACTER).to_string()
            }
            (Kind::Bits(bits), Ty::Prim(BOOL)) => if *bits != 0 { "True" } else { "False" }.into(),
            (Kind::Bits(_), _) => {
                let text = self.show_plain(val).unwrap_or_default();
                text.replace(" | ", ", ")
            }
            (Kind::Struct(_), ty) if self.units.nullable(ty).is_some() => match self.nullable_value(val)? {
                Some(inner) => self.text_of(&inner)?,
                None => String::new(),
            },
            _ => self.call_named(val, "ToString", &[])?.as_text().unwrap_or_default(),
        })
    }

    pub fn type_text(&self, val: &Val) -> String {
        self.units.name(&val.ty)
    }

    // Attributes

    fn display(&self, ty: &Ty) -> Option<Display> {
        for ty in self.units.line(ty) {
            for (name, blob) in self.units.attributes(&ty) {
                if name != "System.Diagnostics.DebuggerDisplayAttribute" {
                    continue;
                }
                let mut reader = Reader(&blob);
                reader.u16();
                let value = reader.text()?;
                let mut found = Display { value, name: None };
                for _ in 0..reader.u16() {
                    reader.u8();
                    let kind = reader.u8();
                    let named = reader.text()?;
                    if kind != STRING {
                        break;
                    }
                    let value = reader.text();
                    if named == "Name" {
                        found.name = value;
                    }
                }
                return Some(found);
            }
        }
        None
    }

    /// Puts values into a text like `Count = {Count}`.
    fn fill_display(&mut self, text: &str, of: &Val, quotes: bool) -> String {
        let scene = std::rc::Rc::new(self.scene_of(of));
        self.fill_with(text, false, |engine, hole, alone| {
            let (code, format) = split_format(hole);
            let val = engine.evaluate_in(&scene, code)?;
            Ok(match val.as_text() {
                Some(text) if format.contains("nq") || !(quotes || alone) => text,
                _ => engine.show_inner(&val),
            })
        })
    }

    /// A value within the text of another: without going round in circles.
    fn show_inner(&mut self, val: &Val) -> String {
        if self.depth > 3 {
            return self.show_plain(val).unwrap_or_else(|| format!("{{{}}}", self.units.name(&val.ty)));
        }
        self.depth += 1;
        let text = self.show(val);
        self.depth -= 1;
        text
    }

    /// Replaces what is in braces. With `doubled` two of them are one that stays.
    pub fn fill_with(
        &mut self,
        text: &str,
        doubled: bool,
        mut hole: impl FnMut(&mut Self, &str, bool) -> Result<String>,
    ) -> String {
        let mut out = String::new();
        let mut rest = text;
        while let Some(at) = rest.find(if doubled { &['{', '\\', '}'][..] } else { &['{', '\\'] }) {
            out.push_str(&rest[..at]);
            let after = &rest[at + 1..];
            let sign = rest.as_bytes()[at] as char;
            if sign == '}' || doubled && sign == '{' && after.starts_with('{') {
                out.push(sign);
                rest = after.strip_prefix(sign).unwrap_or(after);
                continue;
            }
            if rest.as_bytes()[at] == b'\\' {
                // `\{` is a brace.
                let next = after.chars().next();
                match next {
                    Some(c @ ('{' | '}' | '\\')) => out.push(c),
                    Some(c) => out.extend(['\\', c]),
                    None => out.push('\\'),
                }
                rest = &after[next.map_or(0, char::len_utf8)..];
                continue;
            }
            let Some(end) = closing(after) else {
                out.push_str(&rest[at..]);
                return out;
            };
            let alone = text.len() == end + 2;
            match hole(self, &after[..end], alone) {
                Ok(text) => out.push_str(&text),
                Err(error) => out.push_str(&format!("{{{error:#}}}")),
            }
            rest = &after[end + 1..];
        }
        out + rest
    }

    fn proxy(&mut self, val: &Val) -> Option<Val> {
        for ty in self.units.line(&val.ty) {
            for (name, blob) in self.units.attributes(&ty) {
                if name != "System.Diagnostics.DebuggerTypeProxyAttribute" {
                    continue;
                }
                let mut reader = Reader(&blob);
                reader.u16();
                let name = reader.text()?;
                let name = name.split(',').next()?.trim();
                let proxy = self.units.find_ty(name, ty.args().to_vec()).ok()?;
                let made = self.units.methods(&proxy, ".ctor");
                let made = made.iter().find(|constructor| {
                    let params = &constructor.signature.params;
                    params.len() == 1 && self.units.is_a(&val.ty, &params[0])
                })?;
                return self.construct(made, std::slice::from_ref(val)).inspect_err(|e| log::debug!("{e:#}")).ok();
            }
        }
        None
    }

    /// Whether a member is shown: 0 never, 3 only what is in it.
    fn browsable(&self, unit: usize, token: u32) -> u32 {
        let meta = self.units.meta(unit);
        let mut found = meta.attributes(token).into_iter();
        let found = found.find(|(name, _)| name == "System.Diagnostics.DebuggerBrowsableAttribute");
        found.map_or(2, |(_, blob)| Reader(blob.get(2..).unwrap_or_default()).u32())
    }

    // What is inside

    pub fn has_children(&self, val: &Val) -> bool {
        match &val.kind {
            Kind::Object(_) => match &val.ty {
                Ty::Array(..) => self.array(val).is_ok_and(|(count, ..)| count > 0),
                Ty::Prim(OBJECT) => false,
                _ => true,
            },
            Kind::Struct(_) => match self.nullable_value(val) {
                Ok(inner) if self.units.nullable(&val.ty).is_some() => {
                    inner.is_some_and(|inner| self.has_children(&inner))
                }
                _ => self.units.full_name(&val.ty) != "System.Decimal",
            },
            Kind::Bits(_) => matches!(&val.ty, Ty::Pointer(of) if **of != Ty::Prim(VOID)),
            _ => false,
        }
    }

    /// The parts of a value, as the value wants them shown.
    pub fn inside(&mut self, val: &Val, path: &str) -> Vec<Entry> {
        if self.units.nullable(&val.ty).is_some()
            && let Ok(Some(inner)) = self.nullable_value(val)
        {
            return self.inside(&inner, &format!("{}.Value", whole(path)));
        }
        if let Ty::Array(..) = val.ty {
            return self.items(val, path);
        }
        let Some(proxy) = self.proxy(val) else {
            return self.members(val, path);
        };
        let mut found = self.members_of(&proxy, "", true);
        for entry in &mut found {
            // The view is not part of the program. An item can be had from
            // the collection itself, if it lets one ask.
            let indexed = entry.name.starts_with('[') && entry.name.ends_with(']') && !entry.name.contains('{');
            let indexed = indexed && !path.is_empty() && self.units.property(&val.ty, "Item").is_some();
            entry.path = if indexed { format!("{}{}", whole(path), entry.name) } else { String::new() };
        }
        found.push(Entry { name: "Raw View".into(), val: Ok(val.clone()), path: path.into(), what: What::Raw });
        found
    }

    fn items(&mut self, val: &Val, path: &str) -> Vec<Entry> {
        let Ok((count, sizes, lows)) = self.array(val) else {
            return Vec::new();
        };
        let mut found = Vec::new();
        for index in 0..count.min(MAX_ITEMS) {
            let (mut left, mut at) = (index, Vec::new());
            for (size, low) in sizes.iter().zip(&lows).rev() {
                at.push(((left % size) as i32 + low).to_string());
                left /= size;
            }
            at.reverse();
            let mut name = format!("[{}]", at.join(", "));
            let item = self.element(val, index).map_err(|error| format!("{error:#}"));
            let path = if path.is_empty() { String::new() } else { whole(path) + &name };
            // The items of a dictionary's view have names of their own.
            let mut shown = item.clone();
            if let Ok(item) = &item
                && let Some(Display { value, name: Some(format) }) = self.display(&item.ty)
            {
                name = self.fill_display(&format, item, true);
                if value == "{Value}"
                    && let Ok(inner) = self.property_of(item, "Value")
                {
                    shown = Ok(inner);
                }
            }
            found.push(Entry { name, val: shown, path, what: What::Value });
        }
        found
    }

    /// The fields and properties of a value.
    pub fn members(&mut self, val: &Val, path: &str) -> Vec<Entry> {
        self.members_of(val, path, false)
    }

    fn members_of(&mut self, val: &Val, path: &str, public: bool) -> Vec<Entry> {
        let mut found: Vec<Entry> = Vec::new();
        let mut statics = false;
        let part = |name: &str| {
            if path.is_empty() { String::new() } else { format!("{}.{name}", whole(path)) }
        };
        for ty in self.units.line(&val.ty) {
            let properties = self.units.properties(&ty);
            let fields = self.units.fields(&ty);
            statics |= fields.iter().any(Field::is_static);
            let mut add = |entry: Entry, hidden: bool, engine: &mut Self| {
                if hidden {
                    if let Ok(val) = &entry.val {
                        found.extend(engine.inside(val, &entry.path));
                    }
                } else if !found.iter().any(|other| other.name == entry.name) {
                    found.push(entry);
                }
            };
            for field in fields.iter().filter(|field| !field.is_static() && !made::is_made(&field.name)) {
                let state = self.browsable(field.unit, field.token);
                if state == 0 || public && field.flags & 7 != 6 {
                    continue;
                }
                let inner = self.field_of(val, field).map_err(|error| format!("{error:#}"));
                let entry = Entry { name: field.name.clone(), val: inner, path: part(&field.name), what: What::Value };
                add(entry, state == 3, self);
            }
            for property in properties {
                let Some(getter) = property.getter.as_ref().filter(|getter| getter.signature.params.is_empty()) else {
                    continue;
                };
                // Every record has this one; nobody wrote it.
                if property.name == "EqualityContract" {
                    continue;
                }
                let state = self.browsable(property.unit, property.token);
                if getter.signature.is_static
                    || state == 0
                    || property.name.contains('.')
                    || public && self.units.meta(getter.unit).method_flags(getter.token) & 7 != 6
                {
                    continue;
                }
                let inner = self.get(Some(val), &property);
                let name = property.name;
                let inner = inner.map_err(|error| format!("{error:#}"));
                let entry = Entry { path: part(&name), name, val: inner, what: What::Value };
                add(entry, state == 3, self);
            }
        }
        if statics && !path.is_empty() {
            let what = What::Statics(val.ty.clone());
            found.push(Entry { name: "Static members".into(), val: Ok(val.clone()), path: String::new(), what });
        }
        found
    }

    pub fn statics(&mut self, ty: &Ty) -> Vec<Entry> {
        let mut found = Vec::new();
        for ty in self.units.line(ty) {
            let owner = self.units.name(&ty);
            for field in self.units.fields(&ty).into_iter().filter(Field::is_static) {
                let name = made::backing(&field.name).unwrap_or(&field.name).to_string();
                if made::is_made(&name) {
                    continue;
                }
                let val = self.static_field(&field).map_err(|error| format!("{error:#}"));
                found.push(Entry { path: format!("{owner}.{name}"), name, val, what: What::Value });
            }
        }
        found
    }
}

/// An expression that can be followed by `.` or `[`.
pub fn whole(path: &str) -> String {
    let simple = path.chars().all(|c| c.is_alphanumeric() || "_.[]\"".contains(c));
    if simple { path.to_string() } else { format!("({path})") }
}

/// Where the brace that was opened before is closed.
fn closing(text: &str) -> Option<usize> {
    let (mut depth, mut quote) = (0, None);
    for (at, c) in text.char_indices() {
        match (quote, c) {
            (Some(q), c) if q == c => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(c),
            (None, '{') => depth += 1,
            (None, '}') if depth == 0 => return Some(at),
            (None, '}') => depth -= 1,
            _ => {}
        }
    }
    None
}

/// `Name,nq` in two parts. A comma within brackets is part of the code.
fn split_format(hole: &str) -> (&str, &str) {
    let at = hole.rfind(',').filter(|at| hole[at + 1..].chars().all(|c| c.is_alphanumeric() || c == ' '));
    at.map_or((hole, ""), |at| (&hole[..at], &hole[at + 1..]))
}

fn escaped(c: char) -> String {
    match c {
        '\\' => "\\\\".into(),
        '\0' => "\\0".into(),
        '\n' => "\\n".into(),
        '\r' => "\\r".into(),
        '\t' => "\\t".into(),
        '"' => "\\\"".into(),
        c if c.is_control() => format!("\\u{:04x}", c as u32),
        c => c.into(),
    }
}

pub fn quoted(text: &str) -> String {
    format!("\"{}\"", text.chars().map(escaped).collect::<String>())
}

/// A number as .NET writes it.
pub fn number(kind: u8, bits: u64) -> String {
    match kind {
        BOOL => (bits != 0).to_string(),
        R4 => {
            let value = f32::from_bits(bits as u32);
            floating(format!("{value:e}"), 7, value.is_finite(), value.is_nan(), value < 0.0)
        }
        R8 => {
            let value = f64::from_bits(bits);
            floating(format!("{value:e}"), 15, value.is_finite(), value.is_nan(), value < 0.0)
        }
        U1 | U2 | U4 | U8 | UINTPTR => bits.to_string(),
        _ => (bits as i64).to_string(),
    }
}

fn floating(shortest: String, precision: i32, finite: bool, nan: bool, below: bool) -> String {
    if nan {
        return "NaN".into();
    }
    if !finite {
        return if below { "-∞" } else { "∞" }.into();
    }
    let (digits, exponent) = shortest.split_once('e').expect("an exponent");
    let (sign, digits) = digits.strip_prefix('-').map_or(("", digits), |digits| ("-", digits));
    let digits = digits.replace('.', "");
    let point = exponent.parse::<i32>().expect("a number") + 1;
    if digits == "0" {
        return format!("{sign}0");
    }
    if point > precision.max(digits.len() as i32) || point < -3 {
        let rest = if digits.len() > 1 { format!(".{}", &digits[1..]) } else { String::new() };
        let power = point - 1;
        return format!("{sign}{}{rest}E{}{:02}", &digits[..1], if power < 0 { '-' } else { '+' }, power.abs());
    }
    if point <= 0 {
        return format!("{sign}0.{}{digits}", "0".repeat(-point as usize));
    }
    let point = point as usize;
    match digits.len() > point {
        true => format!("{sign}{}.{}", &digits[..point], &digits[point..]),
        false => format!("{sign}{digits}{}", "0".repeat(point - digits.len())),
    }
}

/// A decimal from its flags, its upper 32 bits and its lower 64.
pub fn decimal(flags: u32, high: u32, low: u64) -> String {
    let digits = ((high as u128) << 64 | low as u128).to_string();
    let scale = (flags >> 16 & 0xFF) as usize;
    let digits = format!("{digits:0>width$}", width = scale + 1);
    let (whole, part) = digits.split_at(digits.len() - scale);
    let sign = if flags >> 31 != 0 { "-" } else { "" };
    if part.is_empty() { format!("{sign}{whole}") } else { format!("{sign}{whole}.{part}") }
}

/// The lower 64 bits, the upper 32 and the scale of a decimal.
pub fn decimal_parts(text: &str) -> Option<(u64, u32, u32)> {
    let text = text.replace('_', "");
    let (whole, part) = text.split_once('.').unwrap_or((&text, ""));
    let digits: u128 = format!("{whole}{part}").parse().ok()?;
    let high = u32::try_from(digits >> 64).ok()?;
    (part.len() <= 28).then_some((digits as u64, high, part.len() as u32))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_look_like_in_dotnet() {
        let float = |value: f32| number(R4, value.to_bits() as u64);
        let double = |value: f64| number(R8, value.to_bits());
        assert_eq!(float(9.9), "9.9");
        assert_eq!(float(1e7), "1E+07");
        assert_eq!(float(12345678.0), "12345678");
        assert_eq!(double(1e14), "100000000000000");
        assert_eq!(double(1e15), "1E+15");
        assert_eq!(double(0.0001), "0.0001");
        assert_eq!(double(0.00001), "1E-05");
        assert_eq!(double(-1.5), "-1.5");
        assert_eq!(double(f64::NAN), "NaN");
        assert_eq!(number(I4, -5i64 as u64), "-5");
        assert_eq!(decimal(0x8002_0000, 0, 5), "-0.05");
        assert_eq!(decimal(0, 1, 0), "18446744073709551616");
    }

    #[test]
    fn text_is_quoted_and_braces_are_matched() {
        assert_eq!(quoted("a\"b\n"), "\"a\\\"b\\n\"");
        assert_eq!(closing("a[\"}\"]} b"), Some(6));
        assert_eq!(split_format("Name,nq"), ("Name", "nq"));
        assert_eq!(split_format("Max(1, 2)"), ("Max(1, 2)", ""));
        assert_eq!(whole("a + b"), "(a + b)");
    }
}
