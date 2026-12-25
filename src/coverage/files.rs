//! Coverage in files: opens what `dotnet-coverage`, coverlet and others
//! wrote, and writes Cobertura XML and a page for a browser.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fmt::Write as _,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context as _, Result, bail, ensure};
use roxmltree::{Document, Node as Element, ParsingOptions};

use super::{Kind, Measured, Method, SWITCHES, State, key, place};
use crate::dotnet;

/// Reads a file that some tool wrote, and says when that was.
pub fn open(file: &Path, roots: &[PathBuf], tool: Option<&Path>) -> Result<(Measured, SystemTime)> {
    let since = std::fs::metadata(file)?.modified()?;
    let bytes = std::fs::read(file)?;
    let start: Vec<u8> = bytes.iter().copied().skip_while(|byte| !byte.is_ascii_graphic()).take(1).collect();
    let text = match start == b"<" {
        true => String::from_utf8_lossy(&bytes).into_owned(),
        false => {
            let tool = tool.context("dotnet-coverage reads such files; a run with coverage installs it")?;
            convert(file, tool)?
        }
    };
    let measured = Measured::read(&text, roots, true)?;
    ensure!(!measured.is_empty(), "it is not about code of this solution");
    Ok((measured, since))
}

/// Has the tool turn a `.coverage` file into XML.
fn convert(file: &Path, tool: &Path) -> Result<String> {
    let into = place();
    let mut command = Command::new("dotnet");
    command.arg(tool).args(["merge", "-dco", "-f", "xml", "-o"]).arg(&into).arg(file);
    command.envs(SWITCHES.map(|name| (name, "1"))).stdin(Stdio::null());
    let done = dotnet::hidden(&mut command).output().context("starting dotnet")?;
    let text = std::fs::read_to_string(&into);
    let _ = std::fs::remove_file(&into);
    match text {
        Ok(text) if done.status.success() => Ok(text),
        _ => bail!("dotnet-coverage could not read it"),
    }
}

pub(super) fn parsed(text: &str) -> Result<Document<'_>> {
    // Cobertura files often name their DTD, which is not fetched.
    let options = ParsingOptions { allow_dtd: true, ..Default::default() };
    Ok(Document::parse_with_options(text.trim_start_matches('\u{feff}'), options)?)
}

/// Finds a file of another machine under one of the roots: by the end of
/// its path, with at least one folder.
pub(super) fn found(path: &Path, roots: &[PathBuf]) -> Option<PathBuf> {
    let text = path.to_string_lossy().replace('\\', "/");
    let parts: Vec<&str> = text.split('/').filter(|part| !part.is_empty() && !part.ends_with(':')).collect();
    let ends = (0..parts.len().saturating_sub(1)).map(|from| parts[from..].iter().collect::<PathBuf>());
    ends.flat_map(|end| roots.iter().map(move |root| root.join(&end))).find(|path| path.is_file())
}

fn named<'a, 'b>(node: Element<'a, 'b>, name: &'static str) -> Vec<Element<'a, 'b>> {
    node.descendants().filter(|node| node.has_tag_name(name)).collect()
}

/// Reads Cobertura, which knows lines but not the statements in them.
pub(super) fn cobertura(root: Element, source: impl Fn(&Path) -> Option<PathBuf>, add: &mut dyn FnMut([&str; 4], Method)) {

    let bases: Vec<PathBuf> = named(root, "source").iter().filter_map(|base| Some(base.text()?.trim().into())).collect();
    let mut known: HashMap<&str, Option<PathBuf>> = HashMap::new();
    for package in named(root, "package") {
        let assembly = package.attribute("name").unwrap_or_default();
        let assembly = assembly.strip_suffix(".dll").unwrap_or(assembly);
        let classes = named(package, "class");
        let names: Vec<String> = classes.iter().map(|class| class.attribute("name").unwrap_or_default().replace('/', ".")).collect();
        let all: HashSet<&str> = names.iter().map(String::as_str).collect();
        for (class, name) in classes.iter().zip(&names) {
            let Some(file) = class.attribute("filename") else { continue };
            let place = known.entry(file).or_insert_with(|| {
                let tries = bases.iter().map(|base| base.join(file)).filter(|path| path.is_file());
                tries.chain([PathBuf::from(file)]).find_map(|path| source(&path))
            });
            let Some(place) = place else { continue };
            // A type in another one is not in a namespace of that name.
            let written = class.attribute("name").unwrap_or_default();
            let mut outer = written.split('/').next().unwrap_or_default();
            outer = outer.split(".<").next().unwrap_or(outer);
            while let Some((before, _)) = outer.rsplit_once('.').filter(|(before, _)| all.contains(before)) {
                outer = before;
            }
            let space = outer.rsplit_once('.').map_or("", |(space, _)| space);
            let inner = if space.is_empty() { name } else { &name[space.len() + 1..] };
            let lines = |node: Element| {
                let mut method = Method::default();
                let own = node.children().filter(|child| child.has_tag_name("lines"));
                for line in own.flat_map(|lines| lines.children()).filter(|line| line.has_tag_name("line")) {
                    let number = |name| line.attribute(name).and_then(|text| text.parse::<u64>().ok());
                    let Some(row) = number("number").and_then(|row| row.checked_sub(1)) else { continue };
                    let at = (row as usize, 0);
                    let ran = number("hits").is_some_and(|hits| hits > 0);
                    *method.statements.entry((place.clone(), at, at)).or_default() |= ran;
                }
                method
            };
            let methods = named(*class, "method");
            for method in &methods {
                let get = |name| method.attribute(name).unwrap_or_default();
                add([assembly, space, inner, &format!("{}{}", get("name"), get("signature"))], lines(*method));
            }
            if methods.is_empty() {
                add([assembly, space, inner, "All lines"], lines(*class));
            }
        }
    }
}

fn escaped(text: &str) -> String {
    let text = text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;");
    // Signs that must not be in XML.
    text.chars().filter(|c| !c.is_control() || matches!(c, '\t' | '\n')).collect()
}

/// The lines that have code, and whether some of it ran.
type Lines = BTreeMap<usize, bool>;

fn rate<'a>(lines: impl IntoIterator<Item = &'a Lines>) -> (usize, usize, String) {
    let ran: Vec<bool> = lines.into_iter().flat_map(|lines| lines.values().copied()).collect();
    let covered = ran.iter().filter(|ran| **ran).count();
    let share = if ran.is_empty() { 1. } else { covered as f64 / ran.len() as f64 };
    (covered, ran.len(), format!("{share:.4}"))
}

impl Measured {
    /// As Cobertura, which build servers read. It counts lines.
    pub fn cobertura(&self, root: &Path, now: SystemTime) -> String {
        // Assembly, type and file, and in that the methods.
        let mut classes: BTreeMap<(&str, String, &Path), BTreeMap<&str, Lines>> = BTreeMap::new();
        for ([assembly, space, class, name], method) in &self.found {
            let class = if space.is_empty() { class.clone() } else { format!("{space}.{class}") };
            for ((path, start, end), ran) in &method.statements {
                let lines = classes.entry((assembly, class.clone(), path)).or_default().entry(name).or_default();
                for row in start.0..=end.0 {
                    *lines.entry(row + 1).or_default() |= ran;
                }
            }
        }
        let together: BTreeMap<_, Lines> = classes
            .iter()
            .map(|(class, methods)| {
                let mut all = Lines::new();
                for (row, ran) in methods.values().flatten() {
                    *all.entry(*row).or_default() |= ran;
                }
                (class.clone(), all)
            })
            .collect();
        let written = |lines: &Lines, indent: &str| {
            let line = |(row, ran): (&usize, &bool)| {
                format!("{indent}  <line number=\"{row}\" hits=\"{}\" branch=\"False\" />\n", *ran as u8)
            };
            format!("{indent}<lines>\n{}{indent}</lines>\n", lines.iter().map(line).collect::<String>())
        };
        let (covered, valid, share) = rate(together.values());
        let time = now.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
        let mut text = format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<coverage line-rate=\"{share}\" branch-rate=\"1\" \
             lines-covered=\"{covered}\" lines-valid=\"{valid}\" branches-covered=\"0\" branches-valid=\"0\" \
             complexity=\"0\" version=\"1.9\" timestamp=\"{time}\">\n  <sources>\n    <source>{}</source>\n  \
             </sources>\n  <packages>\n",
            escaped(&root.to_string_lossy()),
        );
        let packages: std::collections::BTreeSet<&str> = classes.keys().map(|(assembly, ..)| *assembly).collect();
        for package in packages {
            let inside = |(assembly, ..): &(&str, String, &Path)| *assembly == package;
            let share = rate(together.iter().filter(|(class, _)| inside(class)).map(|(_, lines)| lines)).2;
            let name = escaped(package);
            let _ = write!(text, "    <package name=\"{name}\" line-rate=\"{share}\" branch-rate=\"1\" complexity=\"0\">\n      <classes>\n");
            for (class, methods) in classes.iter().filter(|(class, _)| inside(class)) {
                let file = class.2.strip_prefix(root).unwrap_or(class.2);
                let (name, file, share) = (escaped(&class.1), escaped(&file.to_string_lossy()), rate([&together[class]]).2);
                let _ = write!(
                    text,
                    "        <class name=\"{name}\" filename=\"{file}\" line-rate=\"{share}\" branch-rate=\"1\" \
                     complexity=\"0\">\n          <methods>\n"
                );
                for (method, lines) in methods {
                    let (name, signature) = method.split_at(method.find(['(']).unwrap_or(method.len()));
                    let (name, signature, share) = (escaped(name), escaped(signature), rate([lines]).2);
                    let _ = write!(
                        text,
                        "            <method name=\"{name}\" signature=\"{signature}\" line-rate=\"{share}\" \
                         branch-rate=\"1\" complexity=\"0\">\n{}            </method>\n",
                        written(lines, "              ")
                    );
                }
                text += "          </methods>\n";
                text += &written(&together[class], "          ");
                text += "        </class>\n";
            }
            text += "      </classes>\n    </package>\n";
        }
        text + "  </packages>\n</coverage>\n"
    }

    /// As one page: the tree, and the source with colours. Files that were
    /// changed since then come without their source.
    pub fn page(&self, name: &str, root: &Path, since: SystemTime) -> String {
        let report = self.report();
        // Each file as it is written, by its key.
        let paths: BTreeMap<PathBuf, &Path> =
            self.found.values().flat_map(|method| method.statements.keys()).map(|(path, ..)| (key(path), &**path)).collect();
        let places: HashMap<&PathBuf, usize> = paths.keys().zip(0..).collect();
        let name = escaped(name);
        let mut text = format!(
            "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n<title>Coverage of {name}</title>\n\
             <style>{STYLE}</style>\n</head>\n<body>\n<h1>Coverage of {name}</h1>\n<table>\n<tr><th>Symbol</th>\
             <th>Coverage</th><th>Uncovered</th><th>Statements</th></tr>\n"
        );
        for node in &report.nodes {
            let part = node.count.percent();
            let mut label = escaped(&node.name);
            if let Some((path, row)) = node.place.as_ref().filter(|_| matches!(node.kind, Kind::Type | Kind::Method)) {
                label = format!("<a href=\"#f{}-{}\">{label}</a>", places[&key(path)], row + 1);
            }
            let _ = writeln!(
                text,
                "<tr class=\"k{}\"><td>{label}</td><td><i><b style=\"width:{part}%\"></b></i> {part}%</td><td>{}</td><td>{}</td></tr>",
                node.kind as usize,
                node.count.total - node.count.covered,
                node.count.total,
            );
        }
        text += "</table>\n";
        for (at, (known, path)) in paths.iter().enumerate() {
            let states: HashMap<usize, State> = report.files.get(known).into_iter().flatten().copied().collect();
            let shown = escaped(&path.strip_prefix(root).unwrap_or(path).to_string_lossy());
            let same = std::fs::metadata(path).and_then(|data| data.modified()).is_ok_and(|changed| changed <= since);
            let source = same.then(|| std::fs::read(path).ok()).flatten();
            let _ = writeln!(text, "<h2 id=\"f{at}\">{shown}</h2>");
            let Some(source) = source else {
                text += "<p>It is not there any more, or was changed after the run.</p>\n";
                continue;
            };
            text += "<pre>";
            let source = String::from_utf8_lossy(&source);
            for (row, line) in source.trim_start_matches('\u{feff}').lines().enumerate() {
                let class = match states.get(&row) {
                    Some(State::Covered) => " class=\"c\"",
                    Some(State::Partly) => " class=\"p\"",
                    Some(State::Uncovered) => " class=\"u\"",
                    None => "",
                };
                let _ = writeln!(text, "<span id=\"f{at}-{0}\"{class}><s>{0:>5}</s> {1}</span>", row + 1, escaped(line));
            }
            text += "</pre>\n";
        }
        text + "</body>\n</html>\n"
    }
}

const STYLE: &str = "body{font:14px system-ui,sans-serif;margin:24px;color:#1f2328;background:#fff}\
h1{font-size:22px}h2{font-size:16px;margin-top:32px}table{border-collapse:collapse}\
th{text-align:left}td,th{padding:2px 14px 2px 0;white-space:nowrap}a{color:#0b57d0}\
i{display:inline-block;width:80px;height:6px;background:#e5484d;margin-right:6px}i b{display:block;height:6px;background:#30a46c}\
.k1 td:first-child{padding-left:16px}.k2 td:first-child{padding-left:32px}\
.k3 td:first-child{padding-left:48px}.k4 td:first-child{padding-left:64px}\
pre{font:12px/1.5 Consolas,monospace;border:1px solid #d0d7de;padding:8px 0;overflow-x:auto}\
pre span{display:inline-block;min-width:100%}pre s{color:#8b949e;text-decoration:none;user-select:none}\
.c{background:#dafbe1}.p{background:#fff3c4}.u{background:#ffdcd9}\
@media(prefers-color-scheme:dark){body{color:#dfe1e5;background:#1e1f22}a{color:#7cacf8}pre{border-color:#43454a}\
.c{background:#1d3a2a}.p{background:#4a3f14}.u{background:#4d2326}}";

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use super::{Measured, open};
    use crate::coverage::{Filter, Kind, State};

    /// The nodes with their depth, what ran and what there is.
    fn rows(measured: &Measured) -> Vec<(usize, String, usize, usize)> {
        let nodes = measured.report().nodes;
        nodes.into_iter().map(|node| (node.kind as usize, node.name, node.count.covered, node.count.total)).collect()
    }

    fn row(kind: Kind, name: &str, covered: usize, total: usize) -> (usize, String, usize, usize) {
        (kind as usize, name.into(), covered, total)
    }

    const LINES: &str = r#"<?xml version="1.0"?>
<!DOCTYPE coverage SYSTEM "http://cobertura.sourceforge.net/xml/coverage-04.dtd">
<coverage><sources><source>/builds/7/shop</source></sources><packages><package name="App"><classes>
<class name="Shop.Cart" filename="App/Cart.cs"><methods>
<method name="Add" signature="(System.Int32)"><lines><line number="3" hits="2" /><line number="4" hits="0" /></lines></method>
</methods><lines><line number="3" hits="2" /><line number="4" hits="0" /></lines></class>
<class name="Shop.Cart/Line" filename="App/Cart.cs"><methods>
<method name="Pay" signature="()"><lines><line number="9" hits="0" /></lines></method></methods></class>
<class name="Shop.Cart/&lt;Pay&gt;d__3" filename="App/Cart.cs"><methods>
<method name="MoveNext" signature="()"><lines><line number="12" hits="1" /></lines></method></methods></class>
<class name="Shop.Gone" filename="App/Gone.cs"><lines><line number="1" hits="1" /></lines></class>
</classes></package></packages></coverage>"#;

    #[test]
    fn cobertura_from_another_machine_is_read_and_written() {
        let root = std::env::temp_dir().join(format!("ridercraft-cobertura-{}", std::process::id()));
        std::fs::create_dir_all(root.join("App")).unwrap();
        let source = root.join("App").join("Cart.cs");
        std::fs::write(&source, "a\n\nif (a < b)\n<b>\n").unwrap();
        let file = root.join("a.xml");
        std::fs::write(&file, LINES).unwrap();
        let roots = [root.join("App"), root.clone()];
        let (read, since) = open(&file, &roots, None).unwrap();
        let expected = [
            row(Kind::Solution, "Total", 2, 4),
            row(Kind::Module, "App", 2, 4),
            row(Kind::Namespace, "Shop", 2, 4),
            row(Kind::Type, "Cart", 2, 3),
            row(Kind::Method, "Add(System.Int32)", 1, 2),
            row(Kind::Method, "Pay", 1, 1),
            row(Kind::Type, "Cart.Line", 0, 1),
            row(Kind::Method, "Pay()", 0, 1),
        ];
        assert_eq!(rows(&read), expected);

        // What is written can be read again, and says the same.
        let written = read.cobertura(&root, SystemTime::UNIX_EPOCH + Duration::from_secs(5));
        assert!(written.contains(r#"lines-covered="2" lines-valid="4""#), "{written}");
        assert!(written.contains(r#"timestamp="5""#) && !written.contains(&source.display().to_string()));
        std::fs::write(&file, written).unwrap();
        assert_eq!(rows(&open(&file, &roots, None).unwrap().0), expected);

        let page = read.page("Shop & Co", &root, since);
        assert!(page.contains("<title>Coverage of Shop &amp; Co</title>"));
        assert!(page.contains(r##"<a href="#f0-3">Add(System.Int32)</a>"##), "{page}");
        assert!(page.contains(r#"<span id="f0-3" class="c"><s>    3</s> if (a &lt; b)</span>"#), "{page}");
        assert!(page.contains(r#"class="u"><s>    4</s> &lt;b&gt;"#));
        let later = read.page("Shop", &root, SystemTime::UNIX_EPOCH);
        assert!(later.contains("changed after the run") && !later.contains("<pre>"));

        std::fs::write(&file, "nothing").unwrap();
        assert!(open(&file, &roots, None).err().unwrap().to_string().contains("dotnet-coverage"));
        std::fs::write(&file, "<html></html>").unwrap();
        assert!(open(&file, &roots, None).is_err());
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// The files that `dotnet-coverage` writes of one program in its three
    /// formats, in the folder with its source: `a.xml` as Cobertura and
    /// `c.coverage` without an argument, `b.xml` as XML with one.
    #[test]
    #[ignore = "needs RIDERCRAFT_COVERED and dotnet-coverage"]
    fn real_files_are_opened_and_merged() {
        let dir = std::path::PathBuf::from(std::env::var_os("RIDERCRAFT_COVERED").unwrap());
        let tool = crate::coverage::installed();
        let read = |name: &str| open(&dir.join(name), &[dir.clone()], tool.as_deref()).unwrap();
        let all = [read("a.xml"), read("b.xml"), read("c.coverage")];
        for (measured, _) in &all {
            println!("{:#?}", rows(measured));
        }
        let names = |measured: &Measured| rows(measured).into_iter().map(|row| (row.0, row.1)).collect::<Vec<_>>();
        assert_eq!(names(&all[1].0), names(&all[2].0));
        let (joined, since) = crate::coverage::join(all.into());
        println!("{:#?}", rows(&joined));
        assert_eq!(names(&joined), names(&read("b.xml").0));
        let page = joined.sifted(&Filter::new("", "type:*.Inner")).page("Shop", &dir, since);
        assert!(!page.contains("(T, string)</a>"));
        std::fs::write(dir.join("page.html"), page).unwrap();
        assert!(joined.report().files.values().flatten().any(|(_, state)| *state == State::Uncovered));
    }
}
