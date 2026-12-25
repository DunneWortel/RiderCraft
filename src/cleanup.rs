//! Tidies up a file of C#: what is not needed goes, and what is left gets the
//! usual style.

use anyhow::Result;
use lsp_types::{DiagnosticSeverity, NumberOrString};
use ropey::Rope;
use serde_json::Value;

use crate::{
    csharp::{self, Buffer, Change},
    inspections::{self, Finding, Strengths},
    settings::Cleanup,
};

/// Removing one thing can make another redundant, but not for ever.
const ROUNDS: usize = 5;

/// What Roslyn mends by itself, and how each of its fixes starts.
const STYLE: &[(&str, &[&str])] = &[
    ("IDE0001", &["Simplify name"]),
    ("IDE0002", &["Simplify member access"]),
    ("IDE0003", &["Remove 'this' qualification"]),
    ("IDE0004", &["Remove unnecessary cast", "Remove Unnecessary Cast"]),
    ("IDE0009", &["Add 'this.'", "Add 'this' qualification"]),
    ("IDE0040", &["Add accessibility modifiers", "Remove accessibility modifiers"]),
    ("IDE0044", &["Add readonly modifier"]),
    ("IDE0049", &["Simplify name"]),
    ("IDE0090", &["'new' expression can be simplified", "Use 'new(...)'"]),
];

fn redundant(found: &Finding) -> bool {
    let empty = found.id.starts_with("Empty") && found.id != "EmptyGeneralCatchClause";
    empty || found.id.starts_with("Redundant") || found.id == "DoubleNegationOperator"
}

/// Removes what the inspections call redundant.
fn trim(text: &str, own: &Strengths) -> String {
    let mut text = text.to_string();
    for _ in 0..ROUNDS {
        let changes = inspections::together(&inspections::inspect(&text, own), redundant);
        if changes.is_empty() {
            break;
        }
        text = csharp::apply(&text, &changes);
    }
    text
}

/// Sorts usings that stand together, those of `System` first. Comments and
/// `#if` keep apart what is around them.
fn sort(text: &str) -> String {
    let mut runs = vec![Vec::new()];
    inspections::walk(text, |node| {
        if node.kind() == "using_directive" {
            let last: Option<&std::ops::Range<usize>> = runs.last().and_then(|run| run.last());
            let next = last.is_some_and(|last| text[last.end..node.start_byte()].trim().is_empty());
            if !next {
                runs.push(Vec::new());
            }
            runs.last_mut().unwrap().push(node.byte_range());
        }
    });
    let key = |using: &str| {
        let global = using.starts_with("global");
        let rest = using.trim_start_matches("global").trim_start().trim_start_matches("using").trim_start();
        let kind = if rest.starts_with("static ") { 1 } else { 2 * usize::from(rest.contains('=')) };
        let name = rest.trim_start_matches("static").trim().trim_end_matches(';').trim_end().to_lowercase();
        let system = name == "system" || name.starts_with("system.");
        (!global, kind, !system, name)
    };
    let mut changes = Vec::<Change>::new();
    for run in runs {
        let mut sorted: Vec<&str> = run.iter().map(|at| &text[at.clone()]).collect();
        sorted.sort_by_key(|using| key(using));
        let moved = run.into_iter().zip(sorted).filter(|(at, new)| text[at.clone()] != **new);
        changes.extend(moved.map(|(at, new)| (at, new.to_string())));
    }
    csharp::apply(text, &changes)
}

/// Goes down the choices of the fixes to one for the whole file whose title is
/// among `titles`.
fn everywhere(fixes: &[Value], titles: &[&str]) -> Option<Value> {
    let fits = |fix: &Value| {
        let title = fix["title"].as_str().unwrap_or_default().trim_start_matches("Fix All: ");
        titles.iter().any(|one| title.starts_with(one))
    };
    fixes.iter().find_map(|fix| {
        let choices = csharp::choices(fix);
        let file = choices.iter().find(|one| one["scope"] == "Document");
        file.filter(|_| fits(fix)).cloned().or_else(|| everywhere(&choices, titles))
    })
}

async fn fixed(buffer: &Buffer, text: &str, fix: Value) -> Result<Option<String>> {
    let rope = Rope::from_str(text);
    let Some(edits) = buffer.fix(&rope, fix).await? else { return Ok(None) };
    // Those that reach into other files are not about style.
    let [(_, edits)] = edits.files.as_slice() else { return Ok(None) };
    Ok(Some(csharp::apply(text, &csharp::changes(&rope, edits)?)))
}

/// Has the server mend what has one of the codes.
async fn mend(buffer: &Buffer, text: String, codes: &[&str], titles: &[&str], all: bool) -> Result<String> {
    let rope = Rope::from_str(&text);
    let found = buffer.diagnostics(&rope).await?;
    let one = found.iter().find(|one| matches!(&one.code, Some(NumberOrString::String(code)) if codes.contains(&&**code)));
    let Some(one) = one else { return Ok(text) };
    use gpui_kit::component::RopeExt as _;
    let at = rope.position_to_offset(&one.range.start);
    let end = rope.position_to_offset(&one.range.end);
    let fixes = buffer.fixes(&rope, at..end).await?;
    let fix = match all {
        true => everywhere(&fixes, titles),
        false => fixes.into_iter().find(|fix| fix["title"].as_str().is_some_and(|title| titles.contains(&title))),
    };
    let Some(fix) = fix else { return Ok(text) };
    Ok(fixed(buffer, &text, fix).await?.unwrap_or(text))
}

/// The text of a file after all that `steps` asks for. The server is left with
/// the text it had.
pub async fn tidy(buffer: &Buffer, old: &str, steps: Cleanup, own: &Strengths) -> Result<String> {
    let new = tidied(buffer, old, steps, own).await;
    buffer.sync(&Rope::from_str(old));
    new
}

async fn tidied(buffer: &Buffer, old: &str, steps: Cleanup, own: &Strengths) -> Result<String> {
    let mut text = old.to_string();
    // A file that does not compile would lose usings it is still to need.
    let found = buffer.diagnostics(&Rope::from_str(&text)).await?;
    let sound = !found.iter().any(|one| one.severity == Some(DiagnosticSeverity::ERROR));
    if steps.redundant {
        text = trim(&text, own);
    }
    if steps.style && sound {
        for (code, titles) in STYLE {
            text = mend(buffer, text, &[code], titles, true).await?;
        }
    }
    if steps.usings && sound {
        text = mend(buffer, text, &["IDE0005", "CS8019"], &["Remove unnecessary usings"], false).await?;
    }
    if steps.sort {
        text = sort(&text);
    }
    if steps.format {
        let rope = Rope::from_str(&text);
        let edits = buffer.format(&rope).await?;
        text = csharp::apply(&text, &csharp::changes(&rope, &edits)?);
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::{sort, tidy, trim};
    use crate::{
        csharp::Buffer,
        inspections::{Strength, Strengths},
        lsp::{self, Client, Event, Language},
        settings::Cleanup,
    };

    #[test]
    fn sorts_usings_that_stand_together() {
        let old = "using Zoo;\nusing A = B.C;\nusing static System.Math;\nusing System.Text;\nusing System;\n\n// Kept apart.\nusing Beta;\nusing Alpha;\n\nclass A;\n";
        let new = "using System;\nusing System.Text;\nusing Zoo;\nusing static System.Math;\nusing A = B.C;\n\n// Kept apart.\nusing Alpha;\nusing Beta;\n\nclass A;\n";
        assert_eq!(sort(old), new);
        assert_eq!(sort(new), new);
        let branches = "using Zoo;\n#if DEBUG\nusing Beta;\n#endif\nusing Alpha;\n";
        assert_eq!(sort(branches), branches);
    }

    #[test]
    fn removes_what_is_redundant() {
        let old = "class A\n{\n    public A() { }\n    void M()\n    {\n        ;\n        return;\n    }\n}\n";
        let new = trim(old, &Strengths::new());
        assert!(!new.contains("A()") && !new.contains("return") && !new.contains(";"), "{new}");
        let own = ["EmptyConstructor", "RedundantJumpStatement", "EmptyStatement"].map(|id| (id.to_string(), Strength::Off));
        assert_eq!(trim(old, &own.into()), old);
    }

    #[test]
    #[ignore = "needs .NET and the C# server"]
    fn tidies_a_real_file() {
        use futures::StreamExt as _;
        let project = r#"<Project Sdk="Microsoft.NET.Sdk"><PropertyGroup><TargetFramework>net11.0</TargetFramework></PropertyGroup></Project>"#;
        let old = "using System.Text;\nusing System.IO;\nusing System;\nclass A {\n  private int count = 1;\n  public string M() { Console.WriteLine(this.count); StringBuilder b = new StringBuilder(); return b.ToString();; }\n}\n";
        let style = "root = true\n[*.cs]\ndotnet_style_qualification_for_field = false:suggestion\ncsharp_style_implicit_object_creation_when_type_is_apparent = true:suggestion\n";
        let dir = lsp::tests::restored("cleanup", "App.csproj", &[("App.csproj", project), ("A.cs", old), (".editorconfig", style)]);
        futures::executor::block_on(async {
            let server = Language::CSharp.installed().expect("the server is installed");
            let (client, mut events) = Client::start(Language::CSharp, &server, &dir.join("App.csproj"), &[]).await.unwrap();
            while events.next().await.expect("the server runs") != Event::Loaded {}
            let buffer = Buffer::open(client.clone(), lsp::uri(&dir.join("A.cs")).unwrap(), &ropey::Rope::from_str(old));
            let all = Cleanup { style: true, ..Cleanup::default() };
            let new = tidy(&buffer, old, all, &Strengths::new()).await.unwrap();
            println!("{new}");
            assert!(new.starts_with("using System;\nusing System.Text;\n"), "{new}");
            for gone in ["System.IO", "this.", ";;", "= new StringBuilder"] {
                assert!(!new.contains(gone), "{gone} is still in {new}");
            }
            assert!(new.contains("    private readonly int count"), "{new}");
        });
        let _ = std::fs::remove_dir_all(&dir);
    }
}
