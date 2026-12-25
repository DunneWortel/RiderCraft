//! Which code counts for coverage: patterns that include or leave out
//! assemblies, namespaces, types and files.

use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq)]
enum What {
    /// An assembly, a namespace or a type.
    Any,
    Assembly,
    Namespace,
    Type,
    File,
}

const KINDS: [(&str, What); 4] =
    [("assembly:", What::Assembly), ("namespace:", What::Namespace), ("type:", What::Type), ("file:", What::File)];

#[derive(Clone, Debug, PartialEq)]
struct Pattern {
    what: What,
    text: String,
}

impl Pattern {
    fn new(text: &str) -> Self {
        let lower = text.to_lowercase();
        let known = KINDS.iter().find_map(|(name, what)| Some((*what, lower.strip_prefix(name)?.trim().to_string())));
        let (what, text) = known.unwrap_or_else(|| {
            let what = if lower.contains(['/', '\\']) { What::File } else { What::Any };
            (what, lower.clone())
        });
        if what != What::File {
            return Self { what, text };
        }
        // The end of a path, unless it says how it starts.
        let text = text.replace('\\', "/");
        let whole = text.starts_with(['*', '/']) || text.contains(':');
        Self { what, text: if whole { text } else { format!("*/{text}") } }
    }

    /// Whether it is about code in this assembly, namespace and type.
    fn names(&self, assembly: &str, space: &str, class: &str) -> bool {
        let is = |name: &str| like(&self.text, name);
        // What is in a namespace or type comes along with it.
        let ends = |name: &str| name.match_indices('.').map(|(at, _)| at).chain([name.len()]).collect::<Vec<_>>();
        let assembly = || is(assembly);
        let spaces = || ends(space).into_iter().any(|end| is(&space[..end]));
        let types = || {
            let before = if space.is_empty() { String::new() } else { format!("{space}.") };
            ends(class).into_iter().any(|end| is(&format!("{before}{}", &class[..end])))
        };
        match self.what {
            What::Any => assembly() || spaces() || types(),
            What::Assembly => assembly(),
            What::Namespace => spaces(),
            What::Type => types(),
            What::File => false,
        }
    }
}

/// `*` stands for any text, `?` for any sign.
fn like(pattern: &str, text: &str) -> bool {
    let (pattern, text): (Vec<char>, Vec<char>) = (pattern.chars().collect(), text.chars().collect());
    let (mut at, mut from) = (0, 0);
    // Where the last `*` was, and how far it reached.
    let mut star: Option<(usize, usize)> = None;
    while from < text.len() {
        match pattern.get(at) {
            Some('*') => {
                star = Some((at, from));
                at += 1;
            }
            Some(c) if *c == '?' || *c == text[from] => (at, from) = (at + 1, from + 1),
            _ => {
                let Some((place, end)) = star else { return false };
                star = Some((place, end + 1));
                (at, from) = (place + 1, end + 1);
            }
        }
    }
    pattern[at..].iter().all(|c| *c == '*')
}

/// The patterns in a line of text.
pub fn split(text: &str) -> impl Iterator<Item = &str> {
    text.split([';', ',', '\n']).map(str::trim).filter(|text| !text.is_empty())
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Filter {
    /// Only this counts, unless there is nothing in it.
    only: Vec<Pattern>,
    leave: Vec<Pattern>,
}

impl Filter {
    pub fn new(only: &str, leave: &str) -> Self {
        let patterns = |text| split(text).map(Pattern::new).collect();
        Self { only: patterns(only), leave: patterns(leave) }
    }

    /// Whether code in an assembly, a namespace and a type, and in a file,
    /// counts.
    pub fn keeps(&self, [assembly, space, class]: [&str; 3], file: &Path) -> bool {
        if self.only.is_empty() && self.leave.is_empty() {
            return true;
        }
        let [assembly, space, class] = [assembly, space, class].map(str::to_lowercase);
        let file = file.to_string_lossy().to_lowercase().replace('\\', "/");
        let about = |pattern: &Pattern| match pattern.what {
            What::File => like(&pattern.text, &file),
            _ => pattern.names(&assembly, &space, &class),
        };
        (self.only.is_empty() || self.only.iter().any(about)) && !self.leave.iter().any(about)
    }
}

#[cfg(test)]
mod tests {
    use super::{Filter, like};
    use std::path::Path;

    #[test]
    fn patterns_have_signs_for_any_text() {
        for (pattern, text, expected) in [
            ("shop", "shop", true),
            ("shop", "shops", false),
            ("shop*", "shop", true),
            ("*.tests", "shop.tests.tests", true),
            ("*a*b", "xaxbxb", true),
            ("*a*b", "xaxbxc", false),
            ("s?op", "shop", true),
            ("", "", true),
            ("", "a", false),
        ] {
            assert_eq!(like(pattern, text), expected, "{pattern} {text}");
        }
    }

    #[test]
    fn code_is_kept_or_left_out() {
        let file = Path::new(r"C:\Shop\App\Migrations\First.cs");
        let keeps = |only: &str, leave: &str| Filter::new(only, leave).keeps(["Shop.App", "Shop.Data", "Cart.Line"], file);
        assert!(keeps("", ""));
        for pattern in [
            "shop.app",
            "Shop*",
            "assembly:Shop.App",
            "namespace:Shop",
            "Shop.Data",
            "type:Shop.Data.Cart",
            "type:*.Line",
            "file:First.cs",
            "Migrations/*",
            r"file: C:\Shop\*",
            "Other; *.App",
        ] {
            assert!(keeps(pattern, ""), "{pattern}");
            assert!(!keeps("", pattern), "{pattern}");
        }
        for pattern in ["Shop.Dat", "assembly:Shop.Data", "namespace:Shop.App", "type:Cart", "file:irst.cs", "App/*.vb"] {
            assert!(!keeps(pattern, ""), "{pattern}");
            assert!(keeps("", pattern), "{pattern}");
        }
        assert!(!keeps("Shop.App", "Shop.Data"));
        assert!(Filter::new("namespace:", "").keeps(["App", "", "Program"], file));
        assert!(!Filter::new("namespace:", "").keeps(["App", "Shop", "Program"], file));
    }
}
