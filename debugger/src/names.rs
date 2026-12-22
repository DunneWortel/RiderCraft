//! The names a compiler makes up. They hold numbers that change when other
//! code comes in before.

use std::ops::Range;

use crate::units::made::split;

/// A made name, taken apart.
#[derive(Clone, Debug, PartialEq)]
pub struct Made {
    /// The name without its numbers.
    pub stem: String,
    /// The method or variable it was made for.
    pub of: String,
    /// Where the number is that stands for the method in its type.
    method: Option<Range<usize>>,
    /// Where the number is that counts such things.
    number: Option<Range<usize>>,
    name: String,
}

impl Made {
    pub fn read(name: &str) -> Option<Self> {
        let (inner, rest) = split(name)?;
        let start = inner.len() + 2;
        let whole = |stem: String, method, number| {
            Some(Self { stem, of: inner.to_string(), method, number, name: name.to_string() })
        };
        // What was made for a lambda has the lambda's numbers.
        if let Some(inner) = Self::read(inner).filter(|made| made.method.is_some() || made.number.is_some()) {
            let further = |range: Range<usize>| range.start + 1..range.end + 1;
            return Some(Self {
                stem: format!("<{}>{}", inner.stem, tail(rest)),
                of: inner.of,
                method: inner.method.map(further),
                number: inner.number.map(further),
                name: name.to_string(),
            });
        }
        if !inner.is_empty() && inner.bytes().all(|b| b.is_ascii_digit()) {
            return whole(format!("<>{}", tail(rest)), None, Some(1..1 + inner.len()));
        }
        let digits = |at: usize| {
            let count = name[at..].bytes().take_while(|b| b.is_ascii_digit()).count();
            (count > 0).then_some(at..at + count)
        };
        let stem = |start: usize, end: usize| format!("{}{}", &name[..start], tail(&name[end..]));
        let local = rest.starts_with("g__").then(|| rest.find('|')).flatten().map(|at| start + at + 1);
        let prefix = |all: &[&str]| all.iter().find(|p| rest.starts_with(**p)).map(|p| start + p.len());

        if let Some(at) = local.or(prefix(&["b__", "c__DisplayClass", "9__"]))
            && let Some(first) = digits(at)
        {
            let second = name[first.end..].starts_with('_').then(|| digits(first.end + 1)).flatten();
            return match second {
                Some(second) => whole(stem(at, second.end), Some(first), Some(second)),
                None => whole(stem(at, first.end), None, Some(first)),
            };
        }
        if let Some(found) = prefix(&["d__", "o__", "c__"]).and_then(digits) {
            return whole(stem(found.start, found.end), Some(found), None);
        }
        if let Some(found) = prefix(&["5__", "u__", "s__", "8__", "7__wrap", "f__AnonymousType"]).and_then(digits) {
            return whole(stem(found.start, found.end), None, Some(found));
        }
        whole(format!("{}{}", &name[..start], tail(rest)), None, None)
    }

    pub fn method(&self) -> Option<u32> {
        self.name[self.method.clone()?].parse().ok()
    }

    pub fn number(&self) -> Option<u32> {
        self.name[self.number.clone()?].parse().ok()
    }

    /// The numbers with what follows: `3_0#1` of `<>9__3_0#1`.
    pub fn numbers(&self) -> &str {
        let start = self.method.as_ref().or(self.number.as_ref()).map_or(self.name.len(), |range| range.start);
        &self.name[start..]
    }

    /// The name with other numbers, and with the edit that brought it if
    /// there is such a name already.
    pub fn with(&self, method: Option<u32>, number: Option<u32>, edit: Option<u32>) -> String {
        let mut name = self.name.clone();
        let mut changes = [(&self.method, method), (&self.number, number)];
        // From the back, so that the places in front stay right.
        changes.sort_by_key(|(range, _)| std::cmp::Reverse(range.as_ref().map(|range| range.start)));
        for (range, number) in changes {
            if let (Some(range), Some(number)) = (range, number) {
                name.replace_range(range.clone(), &number.to_string());
            }
        }
        if let Some(edit) = edit {
            let end = name.rfind('`').unwrap_or(name.len());
            name.insert_str(end, &format!("#{edit}"));
        }
        name
    }

    pub fn is_machine(&self) -> bool {
        self.stem.ends_with(">d__") || self.stem.ends_with(">d")
    }
}

/// What follows the numbers, without the mark of an edit.
fn tail(rest: &str) -> String {
    match rest.split_once('#') {
        Some((before, after)) => format!("{before}{}", after.find('`').map_or("", |at| &after[at..])),
        None => rest.to_string(),
    }
}

/// A name that stays the same when the numbers in it change.
pub fn plain(name: &str) -> String {
    match name.contains('<') || name.starts_with("CS$") {
        true => tail(name).chars().filter(|c| !c.is_ascii_digit()).collect(),
        false => name.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn made_names_are_taken_apart() {
        let read = |name| {
            let made = Made::read(name).unwrap();
            (made.stem.clone(), made.of.clone(), made.method(), made.number())
        };
        let parts = |stem: &str, of: &str, method, number| (stem.to_string(), of.to_string(), method, number);
        assert_eq!(read("<Run>b__3_1"), parts("<Run>b__", "Run", Some(3), Some(1)));
        assert_eq!(read("<Run>b__4"), parts("<Run>b__", "Run", None, Some(4)));
        assert_eq!(read("<Run>g__Add|3_1#2"), parts("<Run>g__Add|", "Run", Some(3), Some(1)));
        assert_eq!(read("<>c__DisplayClass3_0`1"), parts("<>c__DisplayClass`1", "", Some(3), Some(0)));
        assert_eq!(read("<>c"), parts("<>c", "", None, None));
        assert_eq!(read("<Run>d__7"), parts("<Run>d__", "Run", Some(7), None));
        assert_eq!(read("<<Main>$>d__0"), parts("<<Main>$>d__", "<Main>$", Some(0), None));
        assert_eq!(read("<<Run>b__3_1>d"), parts("<<Run>b__>d", "Run", Some(3), Some(1)));
        assert_eq!(read("<sum>5__2"), parts("<sum>5__", "sum", None, Some(2)));
        assert_eq!(read("<0>__Print"), parts("<>__Print", "0", None, Some(0)));
        assert_eq!(read("<Name>k__BackingField").0, "<Name>k__BackingField");
        assert_eq!(Made::read("Name"), None);
    }

    #[test]
    fn names_get_other_numbers() {
        let with = |name, method, number, edit| Made::read(name).unwrap().with(method, number, edit);
        assert_eq!(with("<<Run>b__3_1>d", Some(12), None, Some(1)), "<<Run>b__12_1>d#1");
        assert_eq!(with("<>c__DisplayClass3_0`1", Some(4), Some(10), Some(2)), "<>c__DisplayClass4_10#2`1");
        assert_eq!(Made::read("<>9__3_0#1").unwrap().numbers(), "3_0#1");
        assert_eq!(plain("<>c__DisplayClass3_0#1`1"), "<>c__DisplayClass_`");
    }
}
