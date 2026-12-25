//! What is wrong in the whole solution, also in files that are not open:
//! what the server says, and what the app's own inspections find.

use std::time::SystemTime;

use gpui_kit::{Task, component::{h_flex, input::Rope}};
use serde_json::Value;

use super::*;
use crate::inspections::{self, Finding, Strengths};

actions!([NextErrorInSolution, PreviousErrorInSolution]);

/// How long the solution is left alone after a change.
const PAUSE: Duration = Duration::from_millis(800);
/// Between two questions to the server, which may answer at once.
const BREAK: Duration = Duration::from_millis(500);
/// After a question that it could not answer.
const RETRY: Duration = Duration::from_secs(10);

/// What was found in a file when it was last written.
type Known = HashMap<PathBuf, (SystemTime, Vec<Problem>)>;

pub(super) struct Analysis {
    /// What the server says about each file.
    everywhere: BTreeMap<PathBuf, Vec<Problem>>,
    /// What the inspections find in each file as it is on disk.
    own: BTreeMap<PathBuf, Vec<Problem>>,
    /// What nothing in the solution uses, with the text it was found in.
    unused: HashMap<PathBuf, (String, Vec<Finding>)>,
    known: Known,
    /// How `known` was found.
    strengths: Strengths,
    /// The problems of all kinds, of which the panel lists some.
    all: Vec<Problem>,
    hidden: Vec<Severity>,
    _asking: Option<Task<()>>,
    _looking: Option<Task<()>>,
    pub _cleaning: Option<Task<()>>,
}

impl Default for Analysis {
    fn default() -> Self {
        Self {
            everywhere: BTreeMap::new(),
            own: BTreeMap::new(),
            unused: HashMap::new(),
            known: Known::new(),
            strengths: Strengths::new(),
            all: Vec::new(),
            hidden: vec![Severity::Suggestion],
            _asking: None,
            _looking: None,
            _cleaning: None,
        }
    }
}

pub(super) fn icon(severity: Severity) -> icons::Glyph {
    match severity {
        Severity::Error => icons::ERROR,
        Severity::Warning => icons::WARNING,
        Severity::Suggestion => icons::SUGGESTION,
    }
}

pub(super) fn color(severity: Severity) -> look::Shade {
    match severity {
        Severity::Error => look::ERROR,
        Severity::Warning => look::WARNING,
        Severity::Suggestion => look::SUGGESTION,
    }
}

pub(super) fn place(problem: &Problem) -> Position {
    Position::new(problem.line.saturating_sub(1), problem.column.saturating_sub(1))
}

fn problem(path: &Path, found: &Finding, text: &Rope) -> Option<Problem> {
    let mut said = found.diagnostic(text);
    said.range.start = csharp::to_utf16(text, found.at.start);
    Problem::from_diagnostic(path, &said)
}

/// Files that a build writes, whose problems are not the user's.
fn built(path: &Path) -> bool {
    path.components().any(|part| part.as_os_str().eq_ignore_ascii_case("obj"))
}

/// What a file is known by to the server, and what is wrong with it.
type Report = (String, Vec<String>, Option<(PathBuf, Vec<Problem>)>);

/// Reads the server's answer about the solution. A file in several projects
/// or frameworks comes several times.
fn read(answer: &Value) -> Vec<Report> {
    let mut all = Vec::<Report>::new();
    let mut places = HashMap::<String, usize>::new();
    for item in answer["items"].as_array().into_iter().flatten() {
        let Some(uri) = item["uri"].as_str().filter(|_| item["kind"] == "full") else { continue };
        let at = *places.entry(uri.to_string()).or_insert_with(|| {
            let path = lsp::path(uri).filter(|path| !built(path));
            all.push((uri.to_string(), Vec::new(), path.map(|path| (path, Vec::new()))));
            all.len() - 1
        });
        let (_, ids, file) = &mut all[at];
        ids.extend(item["resultId"].as_str().map(str::to_string));
        let Some((path, problems)) = file else { continue };
        let found: Vec<lsp_types::Diagnostic> = serde_json::from_value(item["items"].clone()).unwrap_or_default();
        for one in found.iter().filter_map(|one| Problem::from_diagnostic(path, one)) {
            if !problems.contains(&one) {
                problems.push(one);
            }
        }
    }
    all
}

/// Where findings are after the text changed, but for those the change touched.
fn moved(found: &[Finding], old: &str, new: &str) -> Vec<Finding> {
    let same = |a: &mut dyn Iterator<Item = u8>, b: &mut dyn Iterator<Item = u8>| {
        a.zip(b).take_while(|(a, b)| a == b).count()
    };
    let before = same(&mut old.bytes(), &mut new.bytes());
    let most = old.len().min(new.len()) - before;
    let after = same(&mut old.bytes().rev(), &mut new.bytes().rev()).min(most);
    let shift = |one: &Finding| {
        let mut one = one.clone();
        if one.at.start >= old.len() - after {
            one.at = one.at.start + new.len() - old.len()..one.at.end + new.len() - old.len();
        } else if one.at.end > before {
            return None;
        }
        Some(one)
    };
    found.iter().filter_map(shift).collect()
}

/// What the inspections find in the text of an open file.
pub(super) fn inspect(path: &Path, text: &str, own: &Strengths, unused: Option<(String, Vec<Finding>)>) -> Vec<Finding> {
    let own = inspections::for_file(path, own);
    let mut found = inspections::inspect(text, &own);
    if let Some((old, unused)) = unused {
        found.extend(moved(&unused, &old, text));
    }
    found
}

pub(super) fn is_csharp(path: &Path) -> bool {
    path.extension().is_some_and(|kind| kind.eq_ignore_ascii_case("cs"))
}

/// Files that names of C# can stand in.
fn mentions(path: &Path) -> bool {
    let kind = path.extension().unwrap_or_default().to_string_lossy().to_lowercase();
    ["cs", "vb", "fs", "fsx", "razor", "cshtml", "xaml", "axaml", "aspx"].contains(&&*kind)
}

struct Found {
    own: BTreeMap<PathBuf, Vec<Problem>>,
    unused: HashMap<PathBuf, (String, Vec<Finding>)>,
    known: Known,
}

fn look(paths: Vec<PathBuf>, open: HashMap<PathBuf, String>, own: &Strengths, mut known: Known) -> Found {
    let mut found = BTreeMap::new();
    let mut now = Known::new();
    let mut texts = Vec::new();
    for path in paths.into_iter().filter(|path| mentions(path)) {
        let text = match open.get(&path) {
            Some(text) => text.clone(),
            None => match std::fs::read(&path) {
                Ok(bytes) => String::from_utf8_lossy(&bytes).replace("\r\n", "\n"),
                Err(_) => continue,
            },
        };
        // An open file has its own check.
        if is_csharp(&path) && !open.contains_key(&path) {
            let when = std::fs::metadata(&path).and_then(|data| data.modified()).ok();
            let old = known.remove(&path).filter(|(then, _)| Some(*then) == when);
            let problems = old.map(|(_, problems)| problems).unwrap_or_else(|| {
                let findings = inspections::inspect(&text, &inspections::for_file(&path, own));
                let rope = if findings.is_empty() { Rope::default() } else { Rope::from(&*text) };
                findings.iter().filter_map(|one| problem(&path, one, &rope)).collect()
            });
            if let Some(when) = when {
                now.insert(path.clone(), (when, problems.clone()));
            }
            found.insert(path.clone(), problems);
        }
        texts.push((path, text));
    }
    let mut unused = inspections::unused(&texts, own);
    let mut told = HashMap::new();
    for (path, text) in texts {
        let Some(findings) = unused.remove(&path) else { continue };
        if let Some(problems) = found.get_mut(&path) {
            let rope = Rope::from(&*text);
            problems.extend(findings.iter().filter_map(|one| problem(&path, one, &rope)));
        }
        told.insert(path, (text, findings));
    }
    found.retain(|_, problems| !problems.is_empty());
    Found { own: found, unused: told, known: now }
}

impl Workspace {
    /// Forgets the solution before.
    pub(super) fn forget_analysis(&mut self) {
        let hidden = std::mem::take(&mut self.analysis.hidden);
        self.analysis = Analysis { hidden, ..Default::default() };
        self.list_problems();
    }

    /// Asks the server about all files, over and over: it answers when
    /// something is new.
    pub(super) fn analyse(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.server.clone() else { return self.analysis._asking = None };
        let on = Settings::of(cx).solution_wide;
        client.cover_solution(on);
        if !on {
            self.analysis._asking = None;
            self.analysis.everywhere.clear();
            self.list_problems();
            return cx.notify();
        }
        if self.analysis._asking.is_some() {
            return;
        }
        self.analysis._asking = Some(cx.spawn(async move |this, cx| {
            let mut known = HashMap::<String, Vec<String>>::new();
            loop {
                let before = known.iter().flat_map(|(uri, ids)| ids.iter().map(move |id| json!({ "uri": uri, "value": id })));
                let before: Vec<Value> = before.collect();
                let answer = client.request("workspace/diagnostic", json!({ "previousResultIds": before })).await;
                let pause = match answer {
                    Ok(answer) => {
                        let mut files = Vec::new();
                        for (uri, ids, file) in cx.background_spawn(async move { read(&answer) }).await {
                            known.insert(uri, ids);
                            files.extend(file);
                        }
                        if !files.is_empty() && this.update(cx, |this, cx| this.take_reports(files, cx)).is_err() {
                            return;
                        }
                        BREAK
                    }
                    Err(error) => {
                        log::warn!("checking the solution: {error:#}");
                        if this.read_with(cx, |this, _| this.server.is_none()).unwrap_or(true) {
                            return;
                        }
                        RETRY
                    }
                };
                cx.background_executor().timer(pause).await;
            }
        }));
    }

    fn take_reports(&mut self, files: Vec<(PathBuf, Vec<Problem>)>, cx: &mut Context<Self>) {
        for (path, problems) in files {
            // This is newer than the build.
            self.built.retain(|problem| problem.path != path);
            match problems.is_empty() {
                true => self.analysis.everywhere.remove(&path),
                false => self.analysis.everywhere.insert(path, problems),
            };
        }
        self.list_problems();
        cx.notify();
    }

    /// Goes over the solution's files with the inspections, a little later.
    pub(super) fn look_over(&mut self, cx: &mut Context<Self>) {
        let settings = Settings::of(cx);
        let own = settings.inspections.clone();
        if !settings.solution_wide {
            self.analysis._looking = None;
            self.analysis.own.clear();
            self.analysis.unused.clear();
            self.list_problems();
            return cx.notify();
        }
        if own != self.analysis.strengths {
            self.analysis.known.clear();
            self.analysis.strengths = own.clone();
        }
        self.analysis._looking = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PAUSE).await;
            let start = this.read_with(cx, |this, cx| {
                let paths = this.scan.as_ref().map(crate::search::paths).unwrap_or_default();
                (paths, this.texts(cx), this.analysis.known.clone())
            });
            let Ok((paths, open, known)) = start else { return };
            let work = async move {
                let open = open.into_iter().map(|(path, text)| (path, text.to_string())).collect();
                look(paths, open, &own, known)
            };
            let found = cx.background_spawn(work).await;
            this.update(cx, |this, cx| this.take_findings(found, cx)).ok();
        }));
    }

    fn take_findings(&mut self, found: Found, cx: &mut Context<Self>) {
        let Found { own, unused, known } = found;
        let before = std::mem::replace(&mut self.analysis.unused, unused);
        (self.analysis.own, self.analysis.known) = (own, known);
        let said = |of: &HashMap<PathBuf, (String, Vec<Finding>)>, path: &Path| {
            of.get(path).map(|(_, found)| found.iter().map(|one| one.message.clone()).collect::<Vec<_>>()).unwrap_or_default()
        };
        for index in 0..self.documents.len() {
            let path = &self.documents[index].path;
            if said(&before, path) != said(&self.analysis.unused, path) {
                self.check(index, Duration::ZERO, cx);
            }
        }
        self.list_problems();
        cx.notify();
    }

    pub(super) fn unused_in(&self, path: &Path) -> Option<(String, Vec<Finding>)> {
        self.analysis.unused.get(path).cloned()
    }

    /// Puts together what is wrong: in open files as they are now, in others
    /// as the server and the inspections see them, or as the last build did.
    pub(super) fn list_problems(&mut self) {
        let closed = |path: &Path| !self.checked.contains_key(path);
        let analysis = &self.analysis;
        let wide = analysis.everywhere.iter().chain(&analysis.own).filter(|(path, _)| closed(path)).flat_map(|(_, all)| all);
        let built = self.built.iter().filter(|problem| closed(&problem.path));
        let mut seen = HashSet::new();
        let all = self.checked.values().flatten().chain(wide).chain(built);
        let mut all: Vec<Problem> = all
            .filter(|problem| seen.insert((&problem.path, problem.line, problem.column, &problem.code)))
            .cloned()
            .collect();
        all.sort_by(|a, b| (&a.path, a.line).cmp(&(&b.path, b.line)));
        self.analysis.all = all;
        self.filter_problems();
    }

    fn filter_problems(&mut self) {
        let Analysis { all, hidden, .. } = &self.analysis;
        self.problems = Rc::new(all.iter().filter(|problem| !hidden.contains(&problem.severity)).cloned().collect());
    }

    pub(super) fn count_problems(&self, severity: Severity) -> usize {
        self.analysis.all.iter().filter(|problem| problem.severity == severity).count()
    }

    /// Lists a kind of problems, or leaves it out.
    pub(super) fn show_kind(&mut self, severity: Severity, cx: &mut Context<Self>) {
        let hidden = &mut self.analysis.hidden;
        match hidden.iter().position(|one| *one == severity) {
            Some(at) => drop(hidden.remove(at)),
            None => hidden.push(severity),
        }
        self.filter_problems();
        cx.notify();
    }

    /// Buttons over the list with the count of each kind.
    pub(super) fn render_kinds(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let kind = |id, name: &'static str, severity| {
            let shown = !self.analysis.hidden.contains(&severity);
            h_flex()
                .id(id)
                .gap(px(4.))
                .px(px(6.))
                .py(px(2.))
                .rounded(px(5.))
                .cursor_pointer()
                .when(shown, |kind| kind.bg(look::CHOSEN.rgb()))
                .hover(|kind| kind.bg(look::FRAME.rgb()))
                .child(icon(severity).sized(14.))
                .child(self.count_problems(severity).to_string())
                .tooltip(move |window, cx| {
                    let what = if shown { "Hide" } else { "Show" };
                    gpui_kit::component::tooltip::Tooltip::new(format!("{what} {name}")).build(window, cx)
                })
                .on_click(cx.listener(move |this, _, _, cx| this.show_kind(severity, cx)))
        };
        h_flex()
            .gap(px(4.))
            .text_sm()
            .child(kind("errors", "errors", Severity::Error))
            .child(kind("warnings", "warnings", Severity::Warning))
            .child(kind("suggestions", "suggestions", Severity::Suggestion))
    }

    /// How many errors the solution has, for the status bar.
    pub(super) fn render_errors(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        self.analysis._asking.as_ref()?;
        let errors = self.count_problems(Severity::Error);
        let icon = if errors > 0 { icons::ERROR } else { icons::NO_PROBLEMS };
        let said = match errors {
            0 => "No errors in the solution".to_string(),
            1 => "1 error in the solution".to_string(),
            _ => format!("{errors} errors in the solution"),
        };
        let part = h_flex().id("solution-errors").flex_none().gap(px(4.)).cursor_pointer().child(icon.sized(14.));
        Some(
            part.when(errors > 0, |part| part.child(errors.to_string()))
                .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(said.clone()).build(window, cx))
                .on_click(cx.listener(|this, _, _, cx| this.show_panel(Panel::Problems, cx))),
        )
    }

    pub(super) fn next_error(&mut self, _: &NextErrorInSolution, window: &mut Window, cx: &mut Context<Self>) {
        self.go_to_error(true, window, cx);
    }

    pub(super) fn previous_error(&mut self, _: &PreviousErrorInSolution, window: &mut Window, cx: &mut Context<Self>) {
        self.go_to_error(false, window, cx);
    }

    fn go_to_error(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let errors = self.analysis.all.iter().filter(|problem| problem.severity == Severity::Error);
        let mut errors: Vec<_> = errors.map(|problem| (problem.path.clone(), place(problem))).collect();
        errors.sort();
        let here = self.here(cx).unwrap_or_default();
        let next = match forward {
            true => errors.iter().find(|at| **at > here).or(errors.first()),
            false => errors.iter().rev().find(|at| **at < here).or(errors.last()),
        };
        match next {
            Some((path, at)) => self.open_file(path, Some(*at), window, cx),
            None => self.set_status("No errors in the solution", cx),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Finding, moved, read};
    use crate::inspections::Strength;
    use serde_json::json;

    #[test]
    fn findings_move_with_their_text() {
        let old = "class A;\nclass B;\nclass C;\n";
        let one = |name: &str| {
            let at = old.find(name).unwrap();
            Finding { id: "", at: at..at + 1, message: name.into(), strength: Strength::Hint, remedy: None }
        };
        let all = [one("A"), one("B"), one("C")];
        let at = |new: &str| moved(&all, old, new).into_iter().map(|one| new[one.at].to_string()).collect::<Vec<_>>();
        assert_eq!(at(old), ["A", "B", "C"]);
        assert_eq!(at("class A;\n\nclass B;\nclass C;\n"), ["A", "B", "C"]);
        assert_eq!(at("class A;\nclass XY;\nclass C;\n"), ["A", "C"]);
        assert_eq!(at(""), [""; 0]);
    }

    #[test]
    fn a_file_of_two_frameworks_is_read_once() {
        let wrong = |code: &str| {
            let at = json!({ "line": 2, "character": 4 });
            json!({ "range": { "start": at, "end": at }, "severity": 1, "code": code, "message": "no" })
        };
        let item = |uri: &str, items: Vec<serde_json::Value>| json!({ "kind": "full", "uri": uri, "resultId": uri, "items": items });
        let found = read(&json!({ "items": [
            item("file:///c:/a/A.cs", vec![wrong("CS1"), wrong("CS2")]),
            item("file:///c:/a/obj/B.cs", vec![wrong("CS1")]),
            item("file:///c:/a/A.cs", vec![wrong("CS2"), wrong("CS3")]),
        ] }));
        assert_eq!(found.len(), 2);
        let (_, ids, file) = &found[0];
        assert_eq!(ids.len(), 2);
        let codes: Vec<_> = file.as_ref().unwrap().1.iter().map(|one| &*one.code).collect();
        assert_eq!(codes, ["CS1", "CS2", "CS3"]);
        assert!(found[1].2.is_none());
    }
}
