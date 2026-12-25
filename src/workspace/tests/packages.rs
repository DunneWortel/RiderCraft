//! NuGet packages in the workspace.

use std::rc::Rc;

use super::*;
use crate::packages::{Found, Installed, Use, Warning};

fn installed(id: &str, project: PathBuf, version: &str, latest: Option<&str>) -> Installed {
    let uses = vec![Use { project, version: version.into() }];
    Installed { id: id.into(), uses, latest: latest.map(String::from), warnings: Vec::new() }
}

#[gpui_kit::test]
fn packages_are_listed_and_selected(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    let project = sample.path("App/App.csproj");
    this.update(cx, |this, cx| {
        let mut json = installed("Json", project.clone(), "1.0.0", Some("2.0.0"));
        json.warnings.push(Warning { text: "It leaks".into(), url: None });
        this.packages.stale = false;
        this.packages.installed = Rc::new(vec![json, installed("Log", project.clone(), "3.0.0", None)]);
        this.packages.found = Rc::new(vec![Found { id: "Jsonic".into(), latest: "1.0.0".into(), ..Default::default() }]);
        this.panel = Some(Panel::Packages);
        // Only what is older than the newest is updated.
        assert_eq!(this.outdated(), [("Json".to_string(), "2.0.0".to_string(), project)]);
        cx.notify();
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("package-Json").is_some());
    assert!(cx.debug_bounds("package-Log").is_some());
    assert!(cx.debug_bounds("package-Jsonic").is_none(), "nothing was searched");

    let row = cx.debug_bounds("package-Log").unwrap();
    cx.simulate_click(row.center(), Default::default());
    this.read_with(cx, |this, _| assert_eq!(this.packages.selected.as_deref(), Some("Log")));

    // Another solution has others.
    this.update(cx, |this, _| {
        this.packages.clear();
        assert!(this.packages.stale && this.packages.installed.is_empty() && this.packages.selected.is_none());
    });
}

/// With a source of its own on the disk.
#[gpui_kit::test]
#[ignore = "needs the .NET SDK"]
fn packages_are_installed_updated_and_removed(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let project = format!(r#"<Project Sdk="Microsoft.NET.Sdk"><PropertyGroup>{TARGET}</PropertyGroup></Project>"#);
    sample.write("App/App.csproj", &project);
    for dir in ["Lib", "feed"] {
        std::fs::create_dir_all(sample.path(dir)).unwrap();
    }
    sample.write("Lib/Tiny.Lib.csproj", &project);
    sample.write(
        "nuget.config",
        r#"<configuration><packageSources><clear /><add key="feed" value="feed" /></packageSources></configuration>"#,
    );
    for version in ["1.0.0", "1.1.0", "2.0.0-beta"] {
        let version = format!("-p:Version={version}");
        crate::dotnet::ask(&["pack", "Lib/Tiny.Lib.csproj", "-o", "feed", &version], &sample.path("")).unwrap();
    }

    let (this, cx) = sample.open(cx);
    let app = sample.path("App/App.csproj");
    let has = |cx: &mut VisualTestContext| {
        this.read_with(cx, |this, _| {
            assert!(!this.packages.working);
            let version = |one: &Installed| (one.id.clone(), one.version(), one.latest.clone());
            this.packages.installed.iter().map(version).collect::<Vec<_>>()
        })
    };
    this.update_in(cx, |this, window, cx| this.show_packages(&super::super::packages::ShowPackages, window, cx));
    cx.run_until_parked();
    assert!(has(cx).is_empty());
    cx.simulate_input("tiny");
    cx.executor().advance_clock(std::time::Duration::from_secs(1));
    cx.run_until_parked();
    this.read_with(cx, |this, _| {
        let found: Vec<_> = this.packages.found.iter().map(|one| (one.id.as_str(), one.latest.as_str())).collect();
        assert_eq!(found, [("Tiny.Lib", "1.1.0")]);
    });
    // Also in that source alone, and not in one that is not there.
    for (source, count) in [("nowhere", 0), ("feed", 1)] {
        this.update(cx, |this, cx| {
            this.packages.source = Some(source.into());
            this.look_again(cx);
        });
        cx.executor().advance_clock(std::time::Duration::from_secs(1));
        cx.run_until_parked();
        this.read_with(cx, |this, _| assert_eq!(this.packages.found.len(), count, "{source}"));
    }
    this.update(cx, |this, cx| this.select_package("Tiny.Lib".into(), cx));
    cx.run_until_parked();
    this.read_with(cx, |this, _| assert_eq!(*this.packages.detail.as_ref().unwrap().0, ["1.1.0", "1.0.0"]));

    let install = |version: &'static str, cx: &mut VisualTestContext| {
        this.update_in(cx, |this, window, cx| {
            this.install_package("Tiny.Lib", version, vec![app.clone()], window, cx)
        });
        cx.run_until_parked();
    };
    install("1.0.0", cx);
    assert_eq!(has(cx), [("Tiny.Lib".into(), "1.0.0".into(), Some("1.1.0".into()))]);
    assert!(sample.read("App/App.csproj").contains(r#"Include="Tiny.Lib" Version="1.0.0""#));

    this.update_in(cx, |this, window, cx| this.update_packages(window, cx));
    cx.run_until_parked();
    assert_eq!(has(cx), [("Tiny.Lib".into(), "1.1.0".into(), None)]);

    // One that does not exist changes nothing.
    install("9.0.0", cx);
    assert_eq!(has(cx), [("Tiny.Lib".into(), "1.1.0".into(), None)]);
    this.update_in(cx, |this, window, cx| this.remove_package("Tiny.Lib", vec![app.clone()], window, cx));
    cx.run_until_parked();
    assert!(has(cx).is_empty());
    assert!(!sample.read("App/App.csproj").contains("Tiny.Lib"));
}
