//! NuGet packages, as `dotnet` lists and finds them, so that the sources and
//! logins of `nuget.config` count here too.

use std::{
    cmp::Ordering,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result, bail};
use serde::Deserialize;
use serde_json::Value;

use crate::dotnet;

/// How many packages a search shows.
const FOUND: &str = "50";

/// A package of a source.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Found {
    pub id: String,
    pub latest: String,
    pub downloads: Option<u64>,
    pub owners: String,
    pub description: String,
    pub url: String,
}

/// A project that has a package.
#[derive(Clone, Debug, PartialEq)]
pub struct Use {
    pub project: PathBuf,
    pub version: String,
}

/// A package that projects have.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Installed {
    pub id: String,
    pub uses: Vec<Use>,
    /// The newest version, if it is not what all have.
    pub latest: Option<String>,
    /// What is known to be wrong with it.
    pub warnings: Vec<Warning>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Warning {
    pub text: String,
    pub url: Option<String>,
}

impl Installed {
    /// Its version, or the span of them.
    pub fn version(&self) -> String {
        let versions = || self.uses.iter().map(|one| one.version.as_str());
        let (Some(first), Some(last)) = (versions().min_by(|a, b| order(a, b)), versions().max_by(|a, b| order(a, b)))
        else {
            return String::new();
        };
        if first == last { first.to_string() } else { format!("{first} – {last}") }
    }

    pub fn of(&self, project: &Path) -> Option<&Use> {
        self.uses.iter().find(|one| one.project == project)
    }
}

/// Which of two versions is newer, by the rules of semantic versioning.
pub fn order(a: &str, b: &str) -> Ordering {
    fn parts(version: &str) -> (Vec<u64>, Option<&str>) {
        let version = version.split('+').next().unwrap_or_default();
        let (numbers, label) = match version.split_once('-') {
            Some((numbers, label)) => (numbers, Some(label)),
            None => (version, None),
        };
        let mut numbers: Vec<u64> = numbers.split('.').map(|part| part.parse().unwrap_or(0)).collect();
        while numbers.last() == Some(&0) {
            numbers.pop();
        }
        (numbers, label)
    }
    let ((a, early_a), (b, early_b)) = (parts(a), parts(b));
    a.cmp(&b).then_with(|| match (early_a, early_b) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(a), Some(b)) => {
            let (mut a, mut b) = (a.split('.'), b.split('.'));
            loop {
                let one = match (a.next(), b.next()) {
                    (None, None) => return Ordering::Equal,
                    (None, _) => return Ordering::Less,
                    (_, None) => return Ordering::Greater,
                    (Some(a), Some(b)) => match (a.parse::<u64>(), b.parse::<u64>()) {
                        (Ok(a), Ok(b)) => a.cmp(&b),
                        (Ok(_), Err(_)) => Ordering::Less,
                        (Err(_), Ok(_)) => Ordering::Greater,
                        _ => a.to_lowercase().cmp(&b.to_lowercase()),
                    },
                };
                if one.is_ne() {
                    return one;
                }
            }
        }
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Listed {
    #[serde(default)]
    projects: Vec<ListedProject>,
    #[serde(default)]
    problems: Vec<ListedProblem>,
}

#[derive(Deserialize)]
struct ListedProblem {
    #[serde(default)]
    text: String,
}

#[derive(Deserialize)]
struct ListedProject {
    path: PathBuf,
    #[serde(default)]
    frameworks: Vec<ListedFramework>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListedFramework {
    #[serde(default)]
    top_level_packages: Vec<ListedPackage>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListedPackage {
    id: String,
    #[serde(default)]
    requested_version: String,
    #[serde(default)]
    resolved_version: String,
    /// Comes with the framework or the SDK.
    #[serde(default)]
    auto_referenced: Value,
    latest_version: Option<String>,
    #[serde(default)]
    vulnerabilities: Vec<Vulnerability>,
    #[serde(default)]
    deprecation_reasons: Vec<String>,
    alternative_package: Option<Alternative>,
}

#[derive(Deserialize)]
struct Vulnerability {
    #[serde(default)]
    severity: String,
    #[serde(alias = "advisoryUrl", alias = "advisoryurl")]
    url: Option<String>,
}

#[derive(Deserialize)]
struct Alternative {
    id: String,
}

/// Reads what `dotnet list package --format json` wrote, with each project once
/// for a package even if several of its frameworks have it.
fn read_list(text: &str) -> Result<Vec<Installed>> {
    // Older versions of dotnet put notes before it.
    let start = text.find('{').context("dotnet did not list the packages")?;
    let listed: Listed = serde_json::from_str(&text[start..]).context("reading what dotnet listed")?;
    let mut all: Vec<Installed> = Vec::new();
    let mut any = false;
    for project in listed.projects {
        // Forward slashes also on Windows, which its other paths do not have.
        let path: PathBuf = project.path.components().collect();
        for package in project.frameworks.into_iter().flat_map(|framework| framework.top_level_packages) {
            any = true;
            if package.auto_referenced == Value::Bool(true) || package.auto_referenced == "true" {
                continue;
            }
            let at = all.iter().position(|one| one.id.eq_ignore_ascii_case(&package.id)).unwrap_or_else(|| {
                all.push(Installed { id: package.id.clone(), ..Default::default() });
                all.len() - 1
            });
            let one = &mut all[at];
            let version = match package.resolved_version.is_empty() {
                true => package.requested_version,
                false => package.resolved_version,
            };
            if one.of(&path).is_none() {
                one.uses.push(Use { project: path.clone(), version: version.clone() });
            }
            if let Some(latest) = package.latest_version
                && order(&latest, &version).is_gt()
                && one.latest.as_ref().is_none_or(|old| order(&latest, old).is_gt())
            {
                one.latest = Some(latest);
            }
            let risks = package.vulnerabilities.into_iter().map(|risk| Warning {
                text: format!("{version} has a vulnerability of {} severity", risk.severity.to_lowercase()),
                url: risk.url,
            });
            let old = (!package.deprecation_reasons.is_empty()).then(|| {
                let reasons = package.deprecation_reasons.join(", ");
                let instead = package.alternative_package.map(|other| format!("; use {} instead", other.id));
                Warning { text: format!("Deprecated ({reasons}){}", instead.unwrap_or_default()), url: None }
            });
            for warning in risks.chain(old) {
                if !one.warnings.contains(&warning) {
                    one.warnings.push(warning);
                }
            }
        }
    }
    if let (false, Some(problem)) = (any, listed.problems.first()) {
        bail!("{}", problem.text);
    }
    all.sort_by_key(|one| one.id.to_lowercase());
    Ok(all)
}

/// The packages that the projects of a solution, or one project, ask for.
pub fn installed(solution: &Path) -> Result<Vec<Installed>> {
    list(solution, &[])
}

fn list(solution: &Path, more: &[&str]) -> Result<Vec<Installed>> {
    let mut args = vec!["list".to_string(), solution.display().to_string(), "package".into()];
    args.extend(["--format", "json"].iter().chain(more).map(|arg| arg.to_string()));
    read_list(&dotnet::ask(&args, solution.parent().unwrap_or(solution))?)
}

/// Adds what the sources know: newer versions, vulnerabilities and whether a
/// package is deprecated. What cannot be asked is left out.
pub fn look_up(mut all: Vec<Installed>, solution: &Path, prerelease: bool) -> Vec<Installed> {
    let newer: &[&str] = if prerelease { &["--outdated", "--include-prerelease"] } else { &["--outdated"] };
    let asked = [newer, &["--vulnerable"], &["--deprecated"]];
    let answers = std::thread::scope(|scope| {
        let asking = asked.map(|args| scope.spawn(move || list(solution, args)));
        asking.map(|one| one.join().unwrap_or_else(|_| bail!("it failed")))
    });
    for (args, answer) in asked.into_iter().zip(answers) {
        match answer {
            Ok(known) => add(&mut all, known),
            Err(error) => log::warn!("dotnet list package {}: {error:#}", args[0]),
        }
    }
    all
}

fn add(all: &mut [Installed], known: Vec<Installed>) {
    for known in known {
        if let Some(one) = all.iter_mut().find(|one| one.id == known.id) {
            one.latest = known.latest.or(one.latest.take());
            one.warnings.extend(known.warnings);
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Searched {
    #[serde(default)]
    search_result: Vec<Source>,
    #[serde(default)]
    problems: Vec<ListedProblem>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Source {
    #[serde(default)]
    packages: Vec<SourcePackage>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SourcePackage {
    id: String,
    #[serde(alias = "version", default)]
    latest_version: String,
    total_downloads: Option<u64>,
    owners: Option<String>,
    description: Option<String>,
    project_url: Option<String>,
}

fn read_search(text: &str) -> Result<Vec<Found>> {
    let start = text.find('{').context("dotnet did not search")?;
    let searched: Searched = serde_json::from_str(&text[start..]).context("reading what dotnet found")?;
    let found: Vec<Found> = (searched.search_result.into_iter().flat_map(|source| source.packages))
        .map(|package| Found {
            id: package.id,
            latest: package.latest_version,
            downloads: package.total_downloads,
            owners: package.owners.unwrap_or_default(),
            description: package.description.unwrap_or_default(),
            url: package.project_url.unwrap_or_default(),
        })
        .collect();
    if let (true, Some(problem)) = (found.is_empty(), searched.problems.first()) {
        bail!("{}", problem.text);
    }
    Ok(found)
}

/// Where to look, and for what.
#[derive(Clone, Debug, Default)]
pub struct Query {
    pub text: String,
    pub prerelease: bool,
    /// The name of a source; without one, all that are on.
    pub source: Option<String>,
    /// Where `dotnet` looks for `nuget.config`.
    pub dir: PathBuf,
}

fn ask(query: &Query, more: &[&str]) -> Result<Vec<Found>> {
    let Query { text, prerelease, source, dir } = query;
    let mut args = vec!["package", "search", text, "--format", "json", "--verbosity", "detailed"];
    args.extend(more);
    if let Some(source) = source {
        args.extend(["--source", source]);
    }
    if *prerelease {
        args.push("--prerelease");
    }
    read_search(&dotnet::ask(&args, dir)?)
}

/// Packages that fit a text; one that several sources have only once.
pub fn search(query: &Query) -> Result<Vec<Found>> {
    let mut all: Vec<Found> = Vec::new();
    for one in ask(query, &["--take", FOUND])? {
        match all.iter_mut().find(|old| old.id.eq_ignore_ascii_case(&one.id)) {
            Some(old) if order(&one.latest, &old.latest).is_gt() => *old = one,
            Some(_) => {}
            None => all.push(one),
        }
    }
    Ok(all)
}

/// All versions of a package, the newest first, and what the newest says of it.
pub fn versions(query: &Query) -> Result<(Vec<String>, Found)> {
    newest_first(ask(query, &["--exact-match"])?).with_context(|| format!("No source has {}", query.text))
}

fn newest_first(mut all: Vec<Found>) -> Option<(Vec<String>, Found)> {
    all.sort_by(|a, b| order(&b.latest, &a.latest));
    let mut versions: Vec<String> = all.iter().map(|one| one.latest.clone()).collect();
    versions.dedup();
    all.into_iter().next().map(|newest| (versions, newest))
}

/// How many downloads, as short as can be: 3.9B.
pub fn short(count: u64) -> String {
    let (unit, name) = match count {
        0..1_000 => return count.to_string(),
        1_000..1_000_000 => (1e3, "K"),
        1_000_000..1_000_000_000 => (1e6, "M"),
        _ => (1e9, "B"),
    };
    let amount = count as f64 / unit;
    if amount < 10. { format!("{amount:.1}{name}") } else { format!("{amount:.0}{name}") }
}

#[cfg(test)]
mod tests {
    use super::{Found, Installed, Use, add, newest_first, order, read_list, read_search, short};

    #[test]
    fn versions_are_ordered() {
        let mut all = ["1.0.0", "2.0.0-rc.2", "1.10.0", "2.0.0", "2.0.0-rc.10", "1.9", "2.0.0-alpha", "2.0.0-rc.2.1"];
        all.sort_by(|a, b| order(a, b));
        assert_eq!(
            all,
            ["1.0.0", "1.9", "1.10.0", "2.0.0-alpha", "2.0.0-rc.2", "2.0.0-rc.2.1", "2.0.0-rc.10", "2.0.0"]
        );
        assert!(order("1.0.0.0", "1.0+meta").is_eq());
    }

    #[test]
    fn installed_packages_are_read() {
        let list = |package: &str| {
            format!(
                r#"{{ "version": 1, "projects": [ {{ "path": "C:/a/A.csproj" }}, {{ "path": "C:/b/B.csproj", "frameworks": [
                {{ "framework": "net8.0", "topLevelPackages": [ {package} ] }},
                {{ "framework": "net9.0", "topLevelPackages": [ {package},
                    {{ "id": "Auto", "resolvedVersion": "1.0.0", "autoReferenced": "true" }} ] }} ] }} ] }}"#
            )
        };
        let mut all = read_list(&list(r#"{ "id": "Json", "requestedVersion": "[1.0, )", "resolvedVersion": "1.0.1" }"#)).unwrap();
        let project = ["C:", "b", "B.csproj"].join(if cfg!(windows) { "\\" } else { "/" });
        let uses = vec![Use { project: project.into(), version: "1.0.1".into() }];
        assert_eq!(all, [Installed { id: "Json".into(), uses, ..Default::default() }]);
        let one = r#"{ "id": "Json", "requestedVersion": "1.0.1", "resolvedVersion": "1.0.1", "#;
        add(&mut all, read_list(&list(&format!(r#"{one} "latestVersion": "2.0.0" }}"#))).unwrap());
        let risk = r#""vulnerabilities": [ { "severity": "High", "advisoryurl": "https://x" } ] }"#;
        add(&mut all, read_list(&list(&format!("{one} {risk}"))).unwrap());
        let old = r#""deprecationReasons": ["Legacy"], "alternativePackage": { "id": "Other", "versionRange": ">= 0" } }"#;
        add(&mut all, read_list(&list(&format!("{one} {old}"))).unwrap());
        assert_eq!(all[0].latest.as_deref(), Some("2.0.0"));
        let said: Vec<_> = all[0].warnings.iter().map(|one| one.text.as_str()).collect();
        assert_eq!(said, ["1.0.1 has a vulnerability of high severity", "Deprecated (Legacy); use Other instead"]);

        let error = read_list(r#"{ "problems": [ { "level": "error", "text": "Run restore" } ], "projects": [] }"#);
        assert_eq!(error.unwrap_err().to_string(), "Run restore");
    }

    #[test]
    fn found_packages_are_read() {
        let found = read_search(
            r#"{ "version": 2, "problems": [], "searchResult": [ { "sourceName": "a", "packages": [] },
            { "sourceName": "b", "packages": [ { "id": "Log", "version": "1.2.0" }, { "id": "Log", "version": "1.10.0",
            "description": "Logs" } ] }, { "sourceName": "c", "packages": [ { "id": "Log", "version": "1.2.0" } ] } ] }"#,
        );
        let (versions, newest) = newest_first(found.unwrap()).unwrap();
        assert_eq!(versions, ["1.10.0", "1.2.0"]);
        assert_eq!(newest, Found { id: "Log".into(), latest: "1.10.0".into(), description: "Logs".into(), ..Default::default() });
    }

    #[test]
    fn counts_are_short() {
        assert_eq!([12, 1_234, 56_000_000, 3_867_718_808].map(short), ["12", "1.2K", "56M", "3.9B"]);
    }
}
