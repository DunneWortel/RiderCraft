//! Package sources and caches in the settings. The solution's `nuget.config`
//! lies in a temporary folder, and tests see no other one.

use super::*;
use crate::{
    sources::{Cache, Scope},
    workspace::{
        packages::ShowPackages,
        preferences::NUGET,
        sources::SourceEditor,
    },
};

const CONFIG: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<configuration>
  <!-- Ours -->
  <packageSources>
    <clear />
    <add key="Main" value="https://main.example/v3/index.json" />
    <add key="Local" value="feed" />
  </packageSources>
</configuration>
"#;

fn open_page(this: &Entity<Workspace>, cx: &mut VisualTestContext) -> Entity<SourceEditor> {
    this.update_in(cx, |this, window, cx| this.show_settings_page(NUGET, window, cx));
    cx.run_until_parked();
    this.read_with(cx, |this, cx| this.preferences.upgrade().unwrap().read(cx).sources.clone())
}

fn names(page: &Entity<SourceEditor>, cx: &mut VisualTestContext) -> Vec<(String, bool)> {
    page.read_with(cx, |page, _| page.sources.iter().map(|one| (one.name.clone(), one.on)).collect())
}

fn fill(page: &Entity<SourceEditor>, texts: [&'static str; 4], cx: &mut VisualTestContext) {
    page.update_in(cx, |page, window, cx| {
        let inputs = [&page.name, &page.url, &page.user, &page.password];
        for (input, text) in inputs.into_iter().zip(texts) {
            input.update(cx, |input, cx| input.set_value(text, window, cx));
        }
        page.save(window, cx);
    });
    cx.run_until_parked();
}

#[gpui_kit::test]
fn sources_are_changed_in_the_settings(cx: &mut TestAppContext) {
    let sample = Sample::new();
    sample.write("nuget.config", CONFIG);
    let (this, cx) = sample.open(cx);
    let page = open_page(&this, cx);
    assert_eq!(names(&page, cx), [("Main".to_string(), true), ("Local".to_string(), true)]);

    // A click on its box turns one off, and leaves the rest of the file.
    let row = cx.debug_bounds("source-1").unwrap();
    cx.simulate_click(gpui_kit::point(row.left() + gpui_kit::px(16.), row.center().y), Default::default());
    cx.run_until_parked();
    assert_eq!(names(&page, cx), [("Main".to_string(), true), ("Local".to_string(), false)]);
    let file = sample.read("nuget.config");
    assert!(file.contains("disabledPackageSources") && file.contains("<!-- Ours -->"), "{file}");

    // A new one, whose password cannot be read in the file.
    page.update_in(cx, |page, window, cx| page.show(None, window, cx));
    fill(&page, ["Own feed", "https://own.example/index.json", "me", "s3cret"], cx);
    let file = sample.read("nuget.config");
    assert_eq!(page.read_with(cx, |page, _| page.said().to_string()).is_empty(), cfg!(windows));
    if cfg!(windows) {
        assert!(file.contains("https://own.example/index.json") && file.contains("\"me\""), "{file}");
        assert_eq!(page.read_with(cx, |page, _| page.shown.clone()).as_deref(), Some("Own feed"));
    }
    assert!(!file.contains("s3cret"), "{file}");

    // One that exists is not added again.
    page.update_in(cx, |page, window, cx| page.show(None, window, cx));
    fill(&page, ["main", "https://other.example", "", ""], cx);
    assert!(page.read_with(cx, |page, _| page.said().starts_with("Not changed")));

    // Another URL for one that is there.
    page.update_in(cx, |page, window, cx| page.show(Some("Main".into()), window, cx));
    fill(&page, ["Main", "https://new.example/v3/index.json", "", ""], cx);
    assert!(sample.read("nuget.config").contains("https://new.example/v3/index.json"));

    // It is only removed after a yes.
    for (answer, left) in [("Cancel", true), ("Remove", false)] {
        page.update_in(cx, |page, window, cx| page.ask_remove(window, cx));
        cx.run_until_parked();
        cx.simulate_prompt_answer(answer);
        cx.run_until_parked();
        assert_eq!(names(&page, cx).iter().any(|(name, _)| name == "Main"), left);
    }
}

#[gpui_kit::test]
fn caches_are_cleared_after_a_question(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    let page = open_page(&this, cx);
    let cache = Cache { name: "temp".into(), path: sample.path("cache"), size: Some(2_500_000) };
    page.update(cx, |page, cx| {
        assert_eq!(page.scope, Scope::Solution);
        page.caches = vec![cache.clone()];
        cx.notify();
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("cache-0").is_some());
    // The answer comes as far as the call that a test may not make.
    for (answer, said) in [("Cancel", ""), ("Clear", "tests do not clear")] {
        page.update_in(cx, |page, window, cx| page.ask_clear(vec![cache.clone()], window, cx));
        cx.run_until_parked();
        cx.simulate_prompt_answer(answer);
        cx.run_until_parked();
        page.read_with(cx, |page, _| assert!(!page.counting && page.said().contains(said), "{}", page.said()));
    }
}

#[gpui_kit::test]
fn packages_can_be_searched_in_one_source(cx: &mut TestAppContext) {
    let sample = Sample::new();
    sample.write("nuget.config", CONFIG);
    let (this, cx) = sample.open(cx);
    this.update_in(cx, |this, window, cx| this.show_packages(&ShowPackages, window, cx));
    cx.run_until_parked();
    this.update(cx, |this, cx| {
        assert_eq!(*this.packages.sources, ["Main", "Local"]);
        this.packages.source = Some("Local".into());
        cx.notify();
    });
    // One that is turned off is no longer looked in.
    let page = open_page(&this, cx);
    page.update(cx, |page, cx| page.turn("Local", false, cx));
    cx.run_until_parked();
    this.read_with(cx, |this, _| {
        assert_eq!(*this.packages.sources, ["Main"]);
        assert_eq!(this.packages.source, None);
    });
}
