//! Which files a search looks through: `*.cs, !*.g.cs`.

use std::path::Path;

use regex::{Regex, RegexBuilder};

/// What the names of files have to look like.
#[derive(Clone, Debug, Default)]
pub struct Mask {
    /// One of these, if there are any.
    wanted: Vec<Regex>,
    /// And none of these.
    unwanted: Vec<Regex>,
}

/// `*` stands for any text and `?` for any sign.
fn pattern(mask: &str) -> Option<Regex> {
    let inner = regex::escape(mask).replace(r"\*", ".*").replace(r"\?", ".");
    RegexBuilder::new(&format!("^(?:{inner})$")).case_insensitive(true).build().ok()
}

impl Mask {
    pub fn new(text: &str) -> Self {
        let mut mask = Self::default();
        for part in text.split([',', ';']).map(str::trim) {
            let (list, part) = match part.strip_prefix('!') {
                Some(part) => (&mut mask.unwanted, part.trim()),
                None => (&mut mask.wanted, part),
            };
            if !part.is_empty() {
                list.extend(pattern(part));
            }
        }
        mask
    }

    pub fn takes(&self, path: &Path) -> bool {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let fits = |list: &[Regex]| list.iter().any(|mask| mask.is_match(&name));
        (self.wanted.is_empty() || fits(&self.wanted)) && !fits(&self.unwanted)
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::Mask;

    #[test]
    fn masks_take_and_leave_out() {
        let takes = |mask: &str, name: &str| Mask::new(mask).takes(&Path::new("some/folder.cs").join(name));
        assert!(takes("", "a.txt") && takes(" , ", "a.txt"));
        assert!(takes("*.cs", "A.CS") && !takes("*.cs", "a.css") && !takes("*.cs", "a.csproj"));
        assert!(takes("*.cs, *.xaml", "a.xaml") && takes("*.cs;*.xaml", "a.xaml"));
        assert!(!takes("*.cs, !*.g.cs", "a.g.cs") && takes("*.cs, !*.g.cs", "a.cs"));
        assert!(takes("!*.json", "a.cs") && !takes("!*.json", "a.json"));
        assert!(takes("App?.c[s]*", "App1.c[s]") && !takes("App?.cs", "App.cs"));
    }
}
