//! Publishing, only ever to folders of the test itself.

use std::{
    path::Path,
    time::{Duration, Instant},
};

use super::*;
use crate::{
    publish::{self, Profile, Target},
    workspace::publish::PublishProject,
};

const TARGET: &str = "<TargetFramework>net$(BundledNETCoreAppTargetFrameworkVersion)</TargetFramework>";

#[gpui_kit::test]
fn the_dialog_writes_a_profile_and_reads_it_again(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    let project = this.read_with(cx, |this, _| this.scan.as_ref().unwrap().solution.projects[0].path.clone());
    this.update_in(cx, |this, window, cx| this.ask_publish(project.clone(), window, cx));
    cx.run_until_parked();
    let bounds = cx.debug_bounds("publish-save").expect("there is no button to save");
    cx.simulate_click(bounds.center(), Default::default());
    cx.run_until_parked();
    let (profiles, _) = publish::read(&project);
    assert_eq!((profiles.len(), profiles[0].name.as_str()), (1, "FolderProfile"));
    assert_eq!(profiles[0].configuration, "Release");
    // Saving it once more is not taken for a clash.
    cx.dispatch_action(PublishProject);
    cx.run_until_parked();
    let bounds = cx.debug_bounds("publish-save").unwrap();
    cx.simulate_click(bounds.center(), Default::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("publish-save").is_none(), "the dialog is still there");
}

fn publishes(sample: &Sample, project: &str, profile: Profile) {
    let project = sample.path(project);
    profile.save(&project, false).unwrap();
    crate::dotnet::ask(&profile.args(&project), project.parent().unwrap()).unwrap();
}

#[test]
#[ignore = "needs the .NET SDK"]
fn projects_are_published_as_their_profiles_say() {
    let sample = Sample::new();
    for dir in ["Con", "Web", "Vb"] {
        std::fs::create_dir_all(sample.path(dir)).unwrap();
    }
    let con = format!(r#"<Project Sdk="Microsoft.NET.Sdk"><PropertyGroup><OutputType>Exe</OutputType>{TARGET}</PropertyGroup></Project>"#);
    sample.write("Con/Con.csproj", &con);
    sample.write("Con/Program.cs", "System.Console.WriteLine(1);");
    sample.write("Vb/Vb.vbproj", &con);
    sample.write("Vb/Program.vb", "Module Program\nSub Main()\nEnd Sub\nEnd Module\n");
    sample.write("Web/Web.csproj", &format!(r#"<Project Sdk="Microsoft.NET.Sdk.Web"><PropertyGroup>{TARGET}</PropertyGroup></Project>"#));
    sample.write("Web/Program.cs", "Microsoft.AspNetCore.Builder.WebApplication.CreateBuilder(args).Build();");

    let to = |project: &str, folder: &str| Profile { folder: folder.into(), ..Profile::new(Target::Folder, Path::new(project)) };
    publishes(&sample, "Con/Con.csproj", to("Con", "../out/con"));
    assert!(sample.path("out/con/Con.dll").is_file());
    publishes(&sample, "Vb/Vb.vbproj", to("Vb", "../out/vb"));
    assert!(sample.path("out/vb/Vb.dll").is_file());
    let web = sample.path("out/web dir").display().to_string();
    publishes(&sample, "Web/Web.csproj", to("Web", &web));
    assert!(sample.path("out/web dir/Web.dll").is_file() && sample.path("out/web dir/web.config").is_file());
}

/// The packs this needs are fetched from NuGet if they are not on the computer.
#[test]
#[ignore = "needs the .NET SDK, and the network for its packs"]
fn a_single_file_brings_net_along() {
    let sample = Sample::new();
    std::fs::create_dir_all(sample.path("Con")).unwrap();
    let con = format!(r#"<Project Sdk="Microsoft.NET.Sdk"><PropertyGroup><OutputType>Exe</OutputType>{TARGET}</PropertyGroup></Project>"#);
    sample.write("Con/Con.csproj", &con);
    sample.write("Con/Program.cs", "System.Console.WriteLine(\"it runs\");");
    let runtime = if cfg!(windows) { "win-x64" } else { "linux-x64" };
    publishes(&sample, "Con/Con.csproj", Profile {
        runtime: runtime.into(),
        self_contained: true,
        single_file: true,
        trimmed: true,
        ready_to_run: true,
        folder: "../out".into(),
        ..Profile::new(Target::Folder, Path::new("Con"))
    });
    let program = sample.path(if cfg!(windows) { "out/Con.exe" } else { "out/Con" });
    let said = std::process::Command::new(program).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&said.stdout).trim(), "it runs");
    assert!(!sample.path("out/Con.dll").exists(), "it is more than one file");
}

#[gpui_kit::test]
#[ignore = "needs the .NET SDK"]
fn publishing_runs_in_a_terminal(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    let project = this.read_with(cx, |this, _| this.scan.as_ref().unwrap().solution.projects[0].path.clone());
    let con = format!(r#"<Project Sdk="Microsoft.NET.Sdk"><PropertyGroup><OutputType>Library</OutputType>{TARGET}</PropertyGroup></Project>"#);
    std::fs::write(&project, con).unwrap();
    sample.write("App/Program.cs", "class Program { }");
    this.update_in(cx, |this, window, cx| this.ask_publish(project.clone(), window, cx));
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(publish::read(&project).0.len(), 1, "the profile was not written");
    let out = project.parent().unwrap().join("bin/Release/publish");
    let start = Instant::now();
    while !std::fs::read_dir(&out).is_ok_and(|mut files| files.any(|file| file.unwrap().path().extension() == Some("dll".as_ref()))) {
        cx.run_until_parked();
        let said = this.read_with(cx, |this, cx| this.shells.list.first().map(|shell| shell.view.read(cx).text()));
        assert!(start.elapsed() < Duration::from_secs(60), "nothing was published: {said:?}");
        std::thread::sleep(Duration::from_millis(100));
    }
    this.read_with(cx, |this, _| assert_eq!(this.shells.list.len(), 1));
}
