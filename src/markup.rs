//! HTML, XML, XAML and project files: where in the markup something is, and
//! what can be written there. HTML is also what the server for Razor asks for.

use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap, HashSet},
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

use anyhow::Result;
use debugger::outline::{self, Type};
use gpui_kit::component::input::{CompletionProvider, DefinitionProvider, EditorState, RopeExt as _};
use gpui_kit::{App, Task, Window, px};
use lsp_types::{
    CompletionContext, CompletionItem, CompletionItemKind, CompletionResponse, CompletionTextEdit, LocationLink,
    Position, TextEdit,
};
use ropey::Rope;
use serde_json::{Value, json};

use crate::{
    csharp,
    lsp::Client,
    settings::Settings,
    snippets::{self, Expansion},
    solution,
};

/// What can be written at a place.
#[derive(Clone, Debug, PartialEq)]
pub enum Place {
    /// Between tags.
    Text,
    /// The name after `<`.
    Tag,
    /// The name after `</`.
    Closing,
    /// The name of an attribute of a tag, which already has some.
    Attribute { tag: String, has: Vec<String> },
    /// Between the quotes, with what is there so far.
    Value { tag: String, attribute: String, before: String },
    /// In a comment and the like.
    Nothing,
}

/// A place in markup.
#[derive(Clone, Debug, PartialEq)]
pub struct Spot {
    pub place: Place,
    /// Where the word starts that is being written.
    pub start: usize,
    /// The elements around it, from the outside in, with their attributes.
    pub around: Vec<(String, Vec<(String, String)>)>,
}

/// Elements that have no end.
const EMPTY: [&str; 14] = [
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source", "track", "wbr",
];

fn is_name(c: char) -> bool {
    c.is_alphanumeric() || "_-.:@".contains(c)
}

/// Finds out what `offset` is in. HTML has elements that need no end.
pub fn spot(text: &str, offset: usize, html: bool) -> Spot {
    let text = &text[..offset];
    let mut around: Vec<(String, Vec<(String, String)>)> = Vec::new();
    let mut at = 0;
    let done = |place, start, around| Spot { place, start, around };
    let name_from = |at: usize| at + text[at..].find(|c| !is_name(c)).unwrap_or(text.len() - at);
    loop {
        let Some(next) = text[at..].find('<').map(|next| at + next) else {
            let word = text[at..].rfind(|c: char| !is_name(c)).map_or(at, |last| {
                at + last + text[at + last..].chars().next().map_or(1, char::len_utf8)
            });
            return done(Place::Text, word, around);
        };
        let rest = &text[next..];
        let marks = [("<!--", "-->"), ("<![CDATA[", "]]>"), ("<?", "?>"), ("<!", ">")];
        if let Some((_, end)) = marks.iter().find(|(start, _)| rest.starts_with(start)) {
            match rest.find(end) {
                Some(found) => at = next + found + end.len(),
                None => return done(Place::Nothing, offset, around),
            }
            continue;
        }
        if rest.starts_with("</") {
            let end = name_from(next + 2);
            if end == text.len() {
                return done(Place::Closing, next + 2, around);
            }
            let name = &text[next + 2..end];
            if let Some(open) = around.iter().rposition(|(open, _)| open == name) {
                around.truncate(open);
            }
            at = text[end..].find('>').map_or(text.len(), |close| end + close + 1);
            continue;
        }
        let mut here = name_from(next + 1);
        let tag = text[next + 1..here].to_string();
        if here == text.len() {
            return done(Place::Tag, next + 1, around);
        }
        if tag.is_empty() {
            // A lone `<` is text.
            at = next + 1;
            continue;
        }
        let mut has: Vec<(String, String)> = Vec::new();
        let names = |has: &[(String, String)]| has.iter().map(|(name, _)| name.clone()).collect::<Vec<_>>();
        let ended = loop {
            here += text[here..].find(|c: char| !c.is_whitespace()).unwrap_or(text.len() - here);
            let Some(c) = text[here..].chars().next() else {
                return done(Place::Attribute { tag, has: names(&has) }, here, around);
            };
            match c {
                '>' => break false,
                '/' if text[here..].starts_with("/>") => break true,
                '<' => {
                    // The tag before was never finished.
                    here -= 1;
                    break true;
                }
                _ => {}
            }
            let end = name_from(here);
            if end == here {
                here += c.len_utf8();
                continue;
            }
            let name = text[here..end].to_string();
            if end == text.len() {
                return done(Place::Attribute { tag, has: names(&has) }, here, around);
            }
            here = end + text[end..].find(|c: char| !c.is_whitespace()).unwrap_or(text.len() - end);
            if !text[here..].starts_with('=') {
                has.push((name, String::new()));
                continue;
            }
            here += 1;
            here += text[here..].find(|c: char| !c.is_whitespace()).unwrap_or(text.len() - here);
            let Some(quote) = text[here..].chars().next().filter(|c| matches!(c, '"' | '\'')) else {
                let end = here + text[here..].find(|c: char| c.is_whitespace() || c == '>').unwrap_or(text.len() - here);
                has.push((name, text[here..end].to_string()));
                here = end;
                continue;
            };
            here += 1;
            let Some(end) = text[here..].find(quote) else {
                let before = text[here..].to_string();
                let word = before.rfind(|c: char| !is_name(c)).map_or(0, |last| {
                    last + before[last..].chars().next().map_or(1, char::len_utf8)
                });
                return done(Place::Value { tag, attribute: name, before }, here + word, around);
            };
            has.push((name, text[here..here + end].to_string()));
            here += end + 1;
        };
        at = (here + if ended { 2 } else { 1 }).min(text.len());
        if ended && text[..at].ends_with('<') {
            at -= 1;
        }
        if !ended && !(html && EMPTY.contains(&tag.to_lowercase().as_str())) {
            // Their text is no markup.
            if html && matches!(tag.as_str(), "script" | "style") {
                match text[at..].find(&format!("</{tag}")) {
                    Some(end) => {
                        at += end;
                        at = text[at..].find('>').map_or(text.len(), |close| at + close + 1);
                        continue;
                    }
                    None => return done(Place::Nothing, offset, around),
                }
            }
            around.push((tag, has));
        }
    }
}

/// The end tag to write after a `>` that was typed just before `offset`.
pub fn end_tag(text: &str, offset: usize, html: bool) -> Option<String> {
    let before = text[..offset].strip_suffix('>')?;
    if before.ends_with(['/', '-', '?', ']', '=']) {
        return None;
    }
    let opening = before.rfind('<')?;
    let after = &before[opening + 1..];
    let name = &after[..after.find(|c| !is_name(c)).unwrap_or(after.len())];
    if !name.starts_with(|c: char| c.is_alphabetic() || c == '_') {
        return None;
    }
    // Only if that `<` starts a tag, which this `>` ends.
    match spot(before, before.len(), html).place {
        Place::Tag | Place::Attribute { .. } => {}
        _ => return None,
    }
    let open = spot(text, offset, html).around;
    if open.last().is_none_or(|(last, _)| last != name) {
        return None;
    }
    // It may have its end already.
    let mut depth = 1;
    let mut rest = &text[offset..];
    while let Some(next) = rest.find('<') {
        rest = &rest[next + 1..];
        let (end, inner) = rest.strip_prefix('/').map_or((false, rest), |inner| (true, inner));
        let Some(inner) = inner.strip_prefix(name).filter(|inner| !inner.starts_with(is_name)) else { continue };
        if end {
            depth -= 1;
        } else if !inner[..inner.find('>').unwrap_or(0)].ends_with('/') {
            depth += 1;
        }
        if depth == 0 {
            // The one found may be the end of an element around this one.
            let same = open.iter().filter(|(open, _)| open == name).count();
            if same < 2 {
                return None;
            }
            depth = 0;
            break;
        }
    }
    (depth >= 0).then(|| format!("</{name}>"))
}

/// The first thing that keeps a file from being XML: its line and column, from 0, and what it is.
pub fn problem(text: &str) -> Option<(Position, String)> {
    let options = roxmltree::ParsingOptions { allow_dtd: true, ..Default::default() };
    let error = roxmltree::Document::parse_with_options(text, options).err()?;
    let at = error.pos();
    let message = error.to_string();
    // It repeats the place.
    let message = message.rsplit_once(" at ").map_or(message.as_str(), |(message, _)| message).to_string();
    Some((Position::new(at.row.saturating_sub(1), at.col.saturating_sub(1)), message))
}

/// Whether the tag in Razor that ends at `offset` is one, and not C#: `List<T>`.
pub fn is_html(text: &str, offset: usize) -> bool {
    let Some(start) = text[..offset].rfind('<') else { return false };
    // C# has nothing or a name before it, HTML space or another tag.
    if !text[..start].chars().next_back().is_none_or(|c| c.is_whitespace() || c == '>') {
        return false;
    }
    text[start + 1..].starts_with(|c: char| c.is_alphabetic())
}

// HTML

const TAGS: &str = "a abbr address area article aside audio b base bdi bdo blockquote body br button canvas caption \
cite code col colgroup data datalist dd del details dfn dialog div dl dt em embed fieldset figcaption figure footer \
form h1 h2 h3 h4 h5 h6 head header hgroup hr html i iframe img input ins kbd label legend li link main map mark menu \
meta meter nav noscript object ol optgroup option output p picture pre progress q rp rt ruby s samp script search \
section select slot small source span strong style sub summary sup svg table tbody td template textarea tfoot th thead \
time title tr track u ul var video wbr";

/// Those that every element has.
const COMMON: &str = "accesskey autofocus class contenteditable dir draggable enterkeyhint hidden id inert inputmode \
lang popover role slot spellcheck style tabindex title translate aria-label aria-labelledby aria-describedby \
aria-hidden aria-expanded aria-controls aria-current aria-live data-";

const EVENTS: &str = "onblur onchange onclick ondblclick onfocus oninput onkeydown onkeyup onload onmousedown \
onmouseenter onmouseleave onmousemove onmouseup onpointerdown onpointermove onpointerup onscroll onsubmit";

const ATTRIBUTES: &[(&str, &str)] = &[
    ("a area", "href target rel download hreflang type ping referrerpolicy"),
    ("audio video", "src controls autoplay loop muted preload crossorigin"),
    ("video", "poster width height playsinline"),
    ("base", "href target"),
    ("blockquote q del ins", "cite"),
    ("button", "type disabled form formaction formmethod name value popovertarget"),
    ("canvas", "width height"),
    ("col colgroup", "span"),
    ("td th", "colspan rowspan headers scope"),
    ("details", "open name"),
    ("dialog", "open"),
    ("fieldset", "disabled form name"),
    ("form", "action method enctype target novalidate autocomplete name rel"),
    ("iframe", "src srcdoc name width height allow allowfullscreen loading sandbox referrerpolicy"),
    ("img", "src alt width height srcset sizes loading decoding fetchpriority crossorigin usemap"),
    ("input", "type name value placeholder checked disabled readonly required min max step minlength maxlength pattern \
size multiple accept autocomplete list form src alt width height"),
    ("label output", "for"),
    ("link", "href rel type media sizes as crossorigin integrity disabled"),
    ("meta", "name content charset http-equiv property"),
    ("meter progress", "value max"),
    ("ol", "start reversed type"),
    ("li data", "value"),
    ("optgroup option", "label disabled"),
    ("option", "value selected"),
    ("script", "src type async defer crossorigin integrity nomodule"),
    ("select", "name multiple size disabled required form autocomplete"),
    ("source", "src srcset type media sizes"),
    ("style", "media"),
    ("template", "shadowrootmode"),
    ("textarea", "name rows cols placeholder disabled readonly required minlength maxlength wrap form autocomplete"),
    ("time del ins", "datetime"),
    ("track", "src kind srclang label default"),
];

const VALUES: &[(&str, &str, &str)] = &[
    ("input", "type", "button checkbox color date datetime-local email file hidden image month number password radio \
range reset search submit tel text time url week"),
    ("button", "type", "button submit reset"),
    ("form", "method", "get post dialog"),
    ("form", "enctype", "application/x-www-form-urlencoded multipart/form-data text/plain"),
    ("a", "target", "_blank _self _parent _top"),
    ("form", "target", "_blank _self _parent _top"),
    ("a", "rel", "noopener noreferrer nofollow external author license next prev"),
    ("link", "rel", "stylesheet icon preload modulepreload preconnect dns-prefetch manifest canonical alternate"),
    ("script", "type", "module importmap text/javascript"),
    ("img", "loading", "lazy eager"),
    ("iframe", "loading", "lazy eager"),
    ("img", "decoding", "async sync auto"),
    ("td", "scope", "row col rowgroup colgroup"),
    ("th", "scope", "row col rowgroup colgroup"),
    ("", "dir", "ltr rtl auto"),
    ("", "contenteditable", "true false plaintext-only"),
    ("", "draggable", "true false"),
    ("", "spellcheck", "true false"),
    ("", "translate", "yes no"),
    ("", "aria-hidden", "true false"),
    ("", "aria-expanded", "true false"),
    ("", "aria-live", "polite assertive off"),
    ("", "popover", "auto manual"),
    ("", "role", "alert button checkbox dialog grid img link list listbox listitem main menu menuitem navigation \
option presentation progressbar radio region row search status tab tablist tabpanel textbox toolbar tooltip tree"),
];

/// Attributes that are set by being there.
const BARE: &str = "autofocus hidden inert controls autoplay loop muted playsinline disabled novalidate \
allowfullscreen checked readonly required multiple reversed selected async defer nomodule default open formnovalidate";

/// Something to write.
#[derive(Clone, Debug, PartialEq)]
struct Item {
    name: String,
    /// What to write, if that is not the name. `$0` is where the cursor goes.
    body: Option<String>,
    about: String,
    kind: CompletionItemKind,
}

fn item(name: impl Into<String>, kind: CompletionItemKind) -> Item {
    Item { name: name.into(), body: None, about: String::new(), kind }
}

/// An attribute with quotes for its value.
fn attribute(name: impl Into<String>, about: &str, kind: CompletionItemKind) -> Item {
    let name = name.into();
    Item { body: Some(format!("{name}=\"$0\"")), about: about.into(), name, kind }
}

fn listed<'a>(list: &'a str, name: &str) -> bool {
    list.split_whitespace().any(|one: &'a str| one == name)
}

fn html(spot: &Spot) -> Vec<Item> {
    match &spot.place {
        Place::Tag => TAGS.split_whitespace().map(|tag| item(tag, CompletionItemKind::CLASS)).collect(),
        Place::Attribute { tag, has } => {
            let own = ATTRIBUTES.iter().filter(|(tags, _)| listed(tags, tag)).flat_map(|(_, all)| all.split_whitespace());
            let all = own.chain(COMMON.split_whitespace()).chain(EVENTS.split_whitespace());
            let left = all.filter(|name| !has.iter().any(|has| has == name));
            left.map(|name| match listed(BARE, name) || name.ends_with('-') {
                true => item(name, CompletionItemKind::PROPERTY),
                false => attribute(name, "", CompletionItemKind::PROPERTY),
            })
            .collect()
        }
        Place::Value { tag, attribute, .. } => {
            let fits = |(of, name, _): &&(&str, &str, &str)| (of.is_empty() || of == tag) && name == attribute;
            let values = VALUES.iter().filter(fits).flat_map(|(_, _, values)| values.split_whitespace());
            values.map(|value| item(value, CompletionItemKind::VALUE)).collect()
        }
        _ => Vec::new(),
    }
}

/// What HTML has to offer at a place, as LSP's completion list.
pub fn html_items(page: &str, at: Position) -> Value {
    let page = Rope::from(page);
    if at.line as usize >= page.lines_len() {
        return json!({ "isIncomplete": false, "items": [] });
    }
    let offset = page.position_to_offset(&csharp::from_utf16(&page, at));
    let spot = spot(&page.to_string(), offset, true);
    let mut found = html(&spot);
    if spot.place == Place::Closing {
        found.extend(spot.around.last().map(|(tag, _)| item(tag.clone(), CompletionItemKind::CLASS)));
    }
    let range = lsp_types::Range { start: csharp::to_utf16(&page, spot.start), end: at };
    let write = |one: Item| {
        json!({
            "label": one.name,
            "kind": one.kind,
            "insertTextFormat": if one.body.is_some() { 2 } else { 1 },
            "textEdit": { "range": range, "newText": one.body.unwrap_or(one.name) },
        })
    };
    json!({ "isIncomplete": false, "items": found.into_iter().map(write).collect::<Vec<_>>() })
}

// Project files

const PROJECT: &[(&str, &str)] = &[
    ("Project", "PropertyGroup ItemGroup Target Import ImportGroup Choose UsingTask Sdk"),
    ("PropertyGroup", "TargetFramework TargetFrameworks OutputType Nullable ImplicitUsings LangVersion RootNamespace \
AssemblyName AllowUnsafeBlocks TreatWarningsAsErrors WarningsAsErrors NoWarn WarningLevel AnalysisLevel AnalysisMode \
EnforceCodeStyleInBuild GenerateDocumentationFile Version VersionPrefix VersionSuffix AssemblyVersion FileVersion \
InformationalVersion Authors Company Product Description Copyright PackageId PackageTags PackageLicenseExpression \
PackageProjectUrl PackageReadmeFile PackageIcon RepositoryUrl RepositoryType IsPackable IsPublishable IsTestProject \
GeneratePackageOnBuild PackAsTool ToolCommandName Configuration Configurations Platform Platforms PlatformTarget \
RuntimeIdentifier RuntimeIdentifiers SelfContained PublishAot PublishSingleFile PublishTrimmed PublishReadyToRun \
InvariantGlobalization ServerGarbageCollection ConcurrentGarbageCollection TieredPGO UseWPF UseWindowsForms UseMaui \
ApplicationIcon ApplicationManifest StartupObject UserSecretsId DebugType DebugSymbols Optimize DefineConstants \
OutputPath BaseOutputPath BaseIntermediateOutputPath AppendTargetFrameworkToOutputPath EnableDefaultCompileItems \
EnableDefaultItems ManagePackageVersionsCentrally RestorePackagesWithLockFile Deterministic SignAssembly \
AssemblyOriginatorKeyFile SatelliteResourceLanguages CopyLocalLockFileAssemblies EnableWindowsTargeting"),
    ("ItemGroup", "PackageReference ProjectReference PackageVersion FrameworkReference Reference Compile Content None \
EmbeddedResource AdditionalFiles Analyzer Using InternalsVisibleTo Folder Resource Page AvaloniaResource Watch \
GlobalPackageReference"),
    ("PackageReference", "Version PrivateAssets IncludeAssets ExcludeAssets Aliases"),
    ("ProjectReference", "PrivateAssets ReferenceOutputAssembly OutputItemType Aliases"),
    ("Target", "Message Exec Copy Delete MakeDir Error Warning CallTarget MSBuild WriteLinesToFile ReadLinesFromFile \
PropertyGroup ItemGroup Touch ZipDirectory"),
    ("Choose", "When Otherwise"),
    ("When", "PropertyGroup ItemGroup"),
    ("Otherwise", "PropertyGroup ItemGroup"),
];

const PROJECT_ATTRIBUTES: &[(&str, &str)] = &[
    ("Project", "Sdk DefaultTargets InitialTargets ToolsVersion"),
    ("PackageReference", "Include Version VersionOverride PrivateAssets IncludeAssets ExcludeAssets Update Remove"),
    ("PackageVersion", "Include Version Update"),
    ("ProjectReference", "Include PrivateAssets ReferenceOutputAssembly OutputItemType"),
    ("Using", "Include Static Alias Remove"),
    ("Import", "Project Sdk"),
    ("Target", "Name BeforeTargets AfterTargets DependsOnTargets Inputs Outputs Returns"),
    ("Exec", "Command WorkingDirectory ContinueOnError ConsoleToMSBuild"),
    ("Copy", "SourceFiles DestinationFolder DestinationFiles SkipUnchangedFiles"),
    ("Message", "Text Importance"),
    ("Error Warning", "Text Code File"),
    ("Compile Content None EmbeddedResource AdditionalFiles Folder Reference Resource Page AvaloniaResource \
FrameworkReference InternalsVisibleTo Analyzer Watch", "Include Exclude Update Remove Link CopyToOutputDirectory \
CopyToPublishDirectory DependentUpon Pack PackagePath Visible"),
];

const PROJECT_VALUES: &[(&str, &str)] = &[
    ("TargetFramework TargetFrameworks", "net11.0 net10.0 net9.0 net8.0 net10.0-windows net8.0-windows net48 \
netstandard2.0 netstandard2.1"),
    ("OutputType", "Exe WinExe Library"),
    ("Nullable", "enable disable warnings annotations"),
    ("ImplicitUsings", "enable disable"),
    ("LangVersion", "latest preview default latestMajor 14 13 12"),
    ("AnalysisLevel", "latest preview latest-all latest-recommended none"),
    ("AnalysisMode", "All Recommended Minimum Default None"),
    ("DebugType", "portable embedded none full pdbonly"),
    ("PlatformTarget", "AnyCPU x64 x86 ARM64"),
    ("RuntimeIdentifier RuntimeIdentifiers", "win-x64 win-arm64 win-x86 linux-x64 linux-arm64 linux-musl-x64 osx-x64 \
osx-arm64 android-arm64 ios-arm64 browser-wasm"),
    ("CopyToOutputDirectory CopyToPublishDirectory", "Never Always PreserveNewest"),
    ("PrivateAssets IncludeAssets ExcludeAssets", "all none compile runtime contentfiles build analyzers native"),
    ("Sdk", "Microsoft.NET.Sdk Microsoft.NET.Sdk.Web Microsoft.NET.Sdk.Worker Microsoft.NET.Sdk.Razor \
Microsoft.NET.Sdk.BlazorWebAssembly"),
    ("OutputItemType", "Analyzer"),
];

/// Ones that are on or off.
const SWITCHES: [&str; 8] = ["Enable", "Is", "Publish", "Use", "Generate", "Allow", "Treat", "Append"];

fn project(spot: &Spot) -> Vec<Item> {
    let (tags, attributes, values) = (CompletionItemKind::PROPERTY, CompletionItemKind::PROPERTY, CompletionItemKind::VALUE);
    let inside = spot.around.last().map_or("", |(tag, _)| tag.as_str());
    let values_of = |name: &str| -> Vec<Item> {
        let known = PROJECT_VALUES.iter().find(|(names, _)| listed(names, name)).map(|(_, values)| *values);
        let switch = SWITCHES.iter().any(|start| name.starts_with(start))
            || ["SelfContained", "Optimize", "Deterministic", "SignAssembly", "ReferenceOutputAssembly", "Pack", "Visible"].contains(&name);
        let all = known.unwrap_or(if switch { "true false" } else { "" });
        all.split_whitespace().map(|value| item(value, values)).collect()
    };
    match &spot.place {
        Place::Tag if spot.around.is_empty() => vec![item("Project", tags)],
        Place::Tag => {
            let all = PROJECT.iter().find(|(tag, _)| *tag == inside).map_or("", |(_, all)| *all);
            all.split_whitespace().map(|name| item(name, tags)).collect()
        }
        Place::Attribute { tag, has } => {
            let own = PROJECT_ATTRIBUTES.iter().filter(|(names, _)| listed(names, tag)).flat_map(|(_, all)| all.split_whitespace());
            let all = own.chain(["Condition", "Label"]).filter(|name| !has.iter().any(|has| has == name));
            all.map(|name| attribute(name, "", attributes)).collect()
        }
        Place::Value { attribute, .. } => values_of(attribute),
        Place::Text => values_of(inside),
        _ => Vec::new(),
    }
}

// XAML

/// The types that XAML can use in a project, from the assemblies it is built with.
#[derive(Default)]
pub struct Names {
    types: HashMap<String, Type>,
    /// The namespaces behind an address.
    spaces: BTreeMap<String, Vec<String>>,
}

impl Names {
    /// Reads what a project refers to. Slow: some hundred files.
    pub fn read(project: &Path) -> Self {
        let mut names = Self::default();
        for file in assemblies(project) {
            let found = std::fs::read(&file).map_err(Into::into).and_then(|data| outline::outline(&data));
            match found {
                Ok(found) => names.add(found),
                Err(error) => log::debug!("reading {}: {error:#}", file.display()),
            }
        }
        names
    }

    fn add(&mut self, found: outline::Outline) {
        for (address, space) in found.spaces {
            let spaces = self.spaces.entry(address).or_default();
            if !spaces.contains(&space) {
                spaces.push(space);
            }
        }
        for one in found.types {
            self.types.entry(one.full()).or_insert(one);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.types.is_empty()
    }

    /// The namespaces that a value of `xmlns` stands for.
    fn behind<'a>(&'a self, address: &'a str) -> Vec<&'a str> {
        let own = address.strip_prefix("clr-namespace:").or_else(|| address.strip_prefix("using:"));
        match own {
            Some(space) => vec![space.split(';').next().unwrap_or_default()],
            None => self.spaces.get(address).into_iter().flatten().map(String::as_str).collect(),
        }
    }

    fn find(&self, spaces: &Spaces, name: &str) -> Option<&Type> {
        let (prefix, name) = name.split_once(':').unwrap_or(("", name));
        let address = spaces.iter().rev().find(|(known, _)| known == prefix).map(|(_, address)| address.as_str())?;
        // A markup extension can leave out the end of its name.
        self.behind(address).iter().find_map(|space| self.types.get(&format!("{space}.{name}")))
    }

    /// A type and those it is derived from.
    fn line<'a>(&'a self, of: &'a Type) -> impl Iterator<Item = &'a Type> {
        std::iter::successors(Some(of), |of| self.types.get(&of.base)).take(50)
    }

    fn is(&self, of: &Type, base: &str) -> bool {
        self.line(of).any(|one| one.full() == base || one.base == base)
    }
}

/// The prefixes that are known at a place, and their addresses.
type Spaces = Vec<(String, String)>;

/// The assemblies a project is compiled with, and its own from the last build.
fn assemblies(project: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let Some(folder) = project.parent() else { return found };
    let read = |path: PathBuf| std::fs::read_to_string(path).unwrap_or_default();
    let assets: Value = serde_json::from_str(&read(folder.join("obj/project.assets.json"))).unwrap_or_default();
    let folders: Vec<PathBuf> =
        assets["packageFolders"].as_object().into_iter().flatten().map(|(folder, _)| folder.into()).collect();
    // One framework is enough.
    let target = assets["targets"].as_object().and_then(|targets| targets.values().next());
    for (library, about) in target.and_then(Value::as_object).into_iter().flatten() {
        let path = assets["libraries"][library]["path"].as_str().unwrap_or_default();
        for (file, _) in about["compile"].as_object().into_iter().flatten().filter(|(file, _)| file.ends_with(".dll")) {
            found.extend(folders.iter().map(|folder| folder.join(path).join(file)).find(|file| file.is_file()));
        }
    }
    let text = read(project.to_path_buf());
    if text.contains("<UseWPF>true") || text.contains("<UseWPF>True") {
        found.extend(newest(&packs().join("Microsoft.WindowsDesktop.App.Ref")).into_iter().flat_map(|pack| {
            let folder = newest(&pack.join("ref")).unwrap_or_default();
            ["PresentationFramework.dll", "PresentationCore.dll", "WindowsBase.dll", "System.Xaml.dll"]
                .map(|file| folder.join(file))
        }));
    }
    // Its own, and through it those of the projects it uses.
    let mut own: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    let name = project.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let mut look = vec![folder.join("bin")];
    while let Some(at) = look.pop() {
        for entry in std::fs::read_dir(at).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                look.push(path);
            } else if path.file_name().is_some_and(|file| file == format!("{name}.dll").as_str())
                && let Ok(changed) = entry.metadata().and_then(|about| about.modified())
            {
                own.push((changed, path));
            }
        }
    }
    if let Some((_, own)) = own.into_iter().max() {
        let beside = own.parent().unwrap_or(folder);
        found.extend(solution::references(project).iter().map(|other| {
            beside.join(other.file_stem().unwrap_or_default()).with_extension("dll")
        }));
        found.push(own);
    }
    found
}

/// Where .NET keeps the assemblies to compile with.
fn packs() -> PathBuf {
    let root = std::env::var_os("DOTNET_ROOT").map(PathBuf::from).filter(|root| root.join("packs").is_dir());
    let usual = std::env::var_os("ProgramFiles").map_or_else(|| "/usr/share".into(), PathBuf::from).join("dotnet");
    root.unwrap_or(usual).join("packs")
}

/// The folder with the highest version in its name.
fn newest(folder: &Path) -> Option<PathBuf> {
    let version = |path: &PathBuf| -> Vec<u32> {
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        name.trim_start_matches("net").split(['.', '-']).filter_map(|part| part.parse().ok()).collect()
    };
    std::fs::read_dir(folder).ok()?.flatten().map(|entry| entry.path()).filter(|path| path.is_dir()).max_by_key(version)
}

const EXTENSIONS: [&str; 9] = [
    "Binding", "StaticResource", "DynamicResource", "TemplateBinding", "RelativeSource", "x:Static", "x:Type",
    "x:Null", "x:Bind",
];

fn xaml(names: &Names, spot: &Spot, text: &str, methods: &[String]) -> Vec<Item> {
    let mut spaces: Spaces = Vec::new();
    for (name, value) in spot.around.iter().flat_map(|(_, attributes)| attributes) {
        match name.split_once(':') {
            Some(("xmlns", prefix)) => spaces.push((prefix.into(), value.clone())),
            _ if name == "xmlns" => spaces.push((String::new(), value.clone())),
            _ => {}
        }
    }
    let typed = &text[spot.start..];
    // `Grid.RowDefinitions` is the property of an element, on its own or as an attribute.
    let owner = |name: &str| names.find(&spaces, name.split('.').next().unwrap_or_default());
    match &spot.place {
        Place::Tag => {
            let mut found = Vec::new();
            if let Some((parent, _)) = spot.around.last()
                && let Some(of) = owner(parent)
            {
                for (name, kind) in names.line(of).flat_map(|one| &one.properties) {
                    found.push(Item { about: short(kind), ..item(format!("{parent}.{name}"), CompletionItemKind::PROPERTY) });
                }
                if parent.contains('.') {
                    found.clear();
                }
            }
            let mut seen = HashSet::new();
            for (prefix, address) in spaces.iter().rev().filter(|(prefix, _)| seen.insert(prefix.clone())) {
                for space in names.behind(address) {
                    for one in names.types.values().filter(|one| one.space == space && one.made && !one.is_enum) {
                        let dull = ["System.Attribute", "System.EventArgs", "System.Exception", "System.Delegate", "System.MulticastDelegate"];
                        if dull.iter().any(|base| names.is(one, base)) {
                            continue;
                        }
                        let name = if prefix.is_empty() { one.name.clone() } else { format!("{prefix}:{}", one.name) };
                        found.push(Item { about: one.space.clone(), ..item(name, CompletionItemKind::CLASS) });
                    }
                }
            }
            found
        }
        Place::Attribute { tag, has } => {
            let mut found = Vec::new();
            if let Some(of) = names.find(&spaces, tag) {
                for one in names.line(of) {
                    found.extend(one.properties.iter().map(|(name, kind)| attribute(name, &short(kind), CompletionItemKind::PROPERTY)));
                    found.extend(one.events.iter().map(|name| attribute(name, "", CompletionItemKind::EVENT)));
                }
            }
            // What the elements around it have for it, and what is asked for by name.
            let mut lenders: Vec<&str> = spot.around.iter().map(|(tag, _)| tag.split('.').next().unwrap_or_default()).collect();
            lenders.extend(typed.split_once('.').map(|(name, _)| name));
            lenders.dedup();
            for lender in lenders {
                let line = names.find(&spaces, lender).into_iter().flat_map(|of| names.line(of));
                for (name, kind) in line.flat_map(|one| &one.attached) {
                    found.push(attribute(format!("{lender}.{name}"), &short(kind), CompletionItemKind::PROPERTY));
                }
            }
            let language = spaces.iter().find(|(_, address)| address.ends_with("/winfx/2006/xaml"));
            if let Some((prefix, _)) = language {
                for name in ["Name", "Key", "Class", "DataType", "FieldModifier", "Uid", "Shared", "TypeArguments"] {
                    found.push(attribute(format!("{prefix}:{name}"), "", CompletionItemKind::KEYWORD));
                }
            }
            let mut seen: HashSet<String> = has.iter().cloned().collect();
            found.retain(|one| seen.insert(one.name.clone()));
            found
        }
        Place::Value { tag, attribute, before } => {
            if let Some(inner) = before.rsplit(['{', ',']).next().filter(|_| before.contains('{')) {
                let extension = inner.trim_start();
                return match extension.split_once(' ') {
                    None => EXTENSIONS.map(|name| item(name, CompletionItemKind::KEYWORD)).to_vec(),
                    Some(("StaticResource" | "DynamicResource", _)) => keys(text).into_iter().map(|key| item(key, CompletionItemKind::VALUE)).collect(),
                    Some(_) => Vec::new(),
                };
            }
            let (of, name) = match attribute.split_once('.') {
                Some((lender, name)) => (names.find(&spaces, lender), name),
                None => (names.find(&spaces, tag), attribute.as_str()),
            };
            let Some(of) = of else { return Vec::new() };
            if names.line(of).any(|one| one.events.iter().any(|event| event == name)) {
                return methods.iter().map(|name| item(name, CompletionItemKind::METHOD)).collect();
            }
            let mut all = names.line(of).flat_map(|one| one.properties.iter().chain(&one.attached));
            let Some((_, kind)) = all.find(|(known, _)| known == name) else { return Vec::new() };
            if kind == "System.Boolean" {
                return ["True", "False"].map(|value| item(value, CompletionItemKind::KEYWORD)).to_vec();
            }
            // Brushes and the like have a class with the usual ones.
            let base = kind.rsplit_once('.').map_or(kind.as_str(), |(space, name)| {
                if name == "IBrush" { return space } else { kind }
            });
            let known = match kind.ends_with("IBrush") {
                true => vec![format!("{base}.Brushes")],
                false => vec![kind.clone(), format!("{kind}s"), format!("{kind}es")],
            };
            let found = known.iter().filter_map(|name| names.types.get(name));
            let values = found.flat_map(|one| one.values.iter().map(|value| (value, one.is_enum)));
            values
                .map(|(value, is_enum)| Item {
                    about: short(kind),
                    ..item(value, if is_enum { CompletionItemKind::ENUM_MEMBER } else { CompletionItemKind::CONSTANT })
                })
                .collect()
        }
        _ => Vec::new(),
    }
}

fn short(name: &str) -> String {
    name.rsplit('.').next().unwrap_or_default().to_string()
}

/// The names of the resources in a file.
fn keys(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    for part in text.split("x:Key=\"").skip(1) {
        let key = part.split('"').next().unwrap_or_default();
        if !key.starts_with('{') && !found.iter().any(|known| known == key) {
            found.push(key.to_string());
        }
    }
    found
}

/// The methods in the code behind a XAML file that can handle an event.
fn handlers(code: &str) -> Vec<String> {
    let mut found = Vec::new();
    for line in code.lines() {
        let Some((before, after)) = line.split_once('(') else { continue };
        let name = before.rsplit(' ').next().unwrap_or_default();
        let returns = before.split_whitespace().rev().nth(1);
        if matches!(returns, Some("void" | "Task")) && after.starts_with("object") && !name.is_empty() {
            found.push(name.to_string());
        }
    }
    found
}

/// What kind of markup a file is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Html,
    Xml,
    Project,
    Xaml,
}

impl Kind {
    pub fn of(path: &Path) -> Option<Self> {
        let extension = path.extension()?.to_str()?.to_lowercase();
        match extension.as_str() {
            "html" | "htm" => Some(Self::Html),
            "xaml" | "axaml" => Some(Self::Xaml),
            "csproj" | "fsproj" | "vbproj" | "props" | "targets" => Some(Self::Project),
            _ => (crate::document::language(path) == "xml").then_some(Self::Xml),
        }
    }
}

/// An open file with markup, for its editor.
pub struct Markup {
    kind: Kind,
    path: PathBuf,
    /// Comes once the assemblies are read.
    pub names: RefCell<Arc<Names>>,
    /// Knows where the types are declared.
    pub client: RefCell<Option<Client>>,
    /// What was offered with places to fill in.
    offered: RefCell<Vec<Expansion>>,
}

impl Markup {
    pub fn new(kind: Kind, path: PathBuf) -> Rc<Self> {
        Rc::new(Self { kind, path, names: RefCell::default(), client: RefCell::default(), offered: RefCell::default() })
    }

    pub fn kind(&self) -> Kind {
        self.kind
    }

    pub fn attach(self: &Rc<Self>, editor: &mut EditorState) {
        let lsp = editor.lsp_mut();
        lsp.completion_provider = Some(self.clone());
        if self.kind == Kind::Xaml {
            lsp.definition_provider = Some(self.clone());
        }
        lsp.completion_menu.max_width = px(480.);
        lsp.set_completion_highlighter(Rc::new(|query, item| {
            let typed = query.trim_start_matches(|c| !csharp::is_word(c));
            csharp::matched(typed, &item.label).map(|(_, ranges)| ranges).unwrap_or_default()
        }));
    }

    /// One that was offered and is now in the text.
    pub fn expansion(&self, written: &str) -> Option<Expansion> {
        self.offered.borrow().iter().find(|one| one.text == written).cloned()
    }

    fn offer(&self, text: &Rope, offset: usize) -> Vec<CompletionItem> {
        let whole = text.to_string();
        let spot = spot(&whole, offset, self.kind == Kind::Html);
        let typed = &whole[spot.start..offset];
        let mut found = match (&spot.place, self.kind) {
            (Place::Closing, _) => {
                let open = spot.around.last().map(|(tag, _)| tag.clone());
                let end = if whole[offset..].starts_with('>') { "" } else { ">" };
                open.map(|tag| Item { body: Some(format!("{tag}{end}")), ..item(tag, CompletionItemKind::CLASS) }).into_iter().collect()
            }
            (_, Kind::Html) => html(&spot),
            (_, Kind::Project) => project(&spot),
            (_, Kind::Xaml) => {
                let mut code = self.path.clone().into_os_string();
                code.push(".cs");
                let code = std::fs::read_to_string(code).unwrap_or_default();
                // The keys may come after the place.
                match &spot.place {
                    Place::Value { before, .. } if before.contains("Resource ") => {
                        keys(&whole).into_iter().map(|key| item(key, CompletionItemKind::VALUE)).collect()
                    }
                    _ => xaml(&self.names.borrow(), &spot, &whole[..offset], &handlers(&code)),
                }
            }
            (_, Kind::Xml) => known(&whole, &spot),
        };
        // A value is there already.
        if matches!(spot.place, Place::Attribute { .. }) && whole[offset..].starts_with('=') {
            found.iter_mut().for_each(|one| one.body = None);
        }
        let mut ranked: Vec<_> = found.into_iter().filter_map(|one| Some((csharp::matched(typed, &one.name)?.0, one))).collect();
        ranked.sort_by(|a, b| (a.0, &a.1.name).cmp(&(b.0, &b.1.name)));
        ranked.truncate(100);
        let range = Range { start: text.offset_to_position(spot.start), end: text.offset_to_position(offset) };
        let mut offered = Vec::new();
        let items = ranked.into_iter().map(|(_, one)| {
            let new_text = match &one.body {
                Some(body) => {
                    let written = snippets::fill_in(&one.name, body);
                    let text = written.text.clone();
                    offered.push(written);
                    text
                }
                None => one.name.clone(),
            };
            CompletionItem {
                label: one.name,
                kind: Some(one.kind),
                detail: Some(one.about).filter(|about| !about.is_empty()),
                text_edit: Some(CompletionTextEdit::Edit(TextEdit {
                    range: lsp_types::Range { start: range.start, end: range.end },
                    new_text,
                })),
                ..Default::default()
            }
        });
        let items = items.collect();
        self.offered.replace(offered);
        items
    }
}

/// The names a file already uses in the same way.
fn known(text: &str, spot: &Spot) -> Vec<Item> {
    let Ok(document) = roxmltree::Document::parse(text) else { return seen(text, spot) };
    let mut found = std::collections::BTreeSet::new();
    let inside = spot.around.last().map(|(tag, _)| tag.as_str());
    for node in document.descendants().filter(|node| node.is_element()) {
        match &spot.place {
            Place::Tag if node.parent().is_some_and(|parent| Some(parent.tag_name().name()) == inside) => {
                found.insert(node.tag_name().name().to_string());
            }
            Place::Attribute { tag, has } if node.tag_name().name() == tag => {
                found.extend(node.attributes().map(|one| one.name().to_string()).filter(|name| !has.contains(name)));
            }
            _ => {}
        }
    }
    to_items(found, spot)
}

/// The same for a file that is not finished, as while a tag is being written.
fn seen(text: &str, spot: &Spot) -> Vec<Item> {
    let mut found = std::collections::BTreeSet::new();
    for (at, _) in text.match_indices('<').filter(|(at, _)| at + 1 != spot.start) {
        let rest = &text[at + 1..];
        let name = &rest[..rest.find(|c| !is_name(c)).unwrap_or(rest.len())];
        if name.is_empty() {
            continue;
        }
        match &spot.place {
            Place::Tag => {
                found.insert(name.to_string());
            }
            Place::Attribute { tag, has } if tag == name => {
                let inner = &rest[name.len()..rest.find('>').unwrap_or(rest.len()).max(name.len())];
                let parts = inner.split('=').map(|part| part.rsplit(char::is_whitespace).next().unwrap_or_default());
                let parts = parts.filter(|part| !part.is_empty() && part.chars().all(is_name));
                found.extend(parts.map(str::to_string).filter(|name| !has.contains(name)));
            }
            _ => {}
        }
    }
    to_items(found, spot)
}

fn to_items(found: std::collections::BTreeSet<String>, spot: &Spot) -> Vec<Item> {
    let tag = spot.place == Place::Tag;
    let write = |name| match tag {
        true => item(name, CompletionItemKind::CLASS),
        false => attribute(name, "", CompletionItemKind::PROPERTY),
    };
    found.into_iter().map(write).collect()
}

impl CompletionProvider for Markup {
    fn completions(
        &self,
        text: &Rope,
        offset: usize,
        _: CompletionContext,
        _: &mut Window,
        _: &mut App,
    ) -> Task<Result<CompletionResponse>> {
        Task::ready(Ok(CompletionResponse::Array(self.offer(text, offset))))
    }

    fn is_completion_trigger(&self, _: usize, typed: &str, cx: &mut App) -> bool {
        if !Settings::of(cx).complete {
            return false;
        }
        let mut typed = typed.chars();
        matches!((typed.next(), typed.next()), (Some(c), None) if csharp::is_word(c) || "<./:-{ ".contains(c))
    }
}

/// The name around `offset` that C# could have declared.
fn name_at(text: &str, offset: usize) -> &str {
    let start = text[..offset].rfind(|c| !csharp::is_word(c)).map_or(0, |at| {
        at + text[at..].chars().next().map_or(1, char::len_utf8)
    });
    let end = offset + text[offset..].find(|c| !csharp::is_word(c)).unwrap_or(text.len() - offset);
    &text[start..end]
}

impl DefinitionProvider for Markup {
    /// The class of an element, or what else in the code is called so.
    fn definitions(&self, text: &Rope, offset: usize, _: &mut Window, cx: &mut App) -> Task<Result<Vec<LocationLink>>> {
        let whole = text.to_string();
        let name = name_at(&whole, offset).to_string();
        let Some(client) = self.client.borrow().clone().filter(|_| !name.is_empty()) else {
            return Task::ready(Ok(Vec::new()));
        };
        let answer = client.request("workspace/symbol", json!({ "query": name }));
        cx.spawn(async move |_| {
            let answer = answer.await?;
            let mut found = Vec::new();
            for one in answer.as_array().into_iter().flatten().filter(|one| one["name"].as_str().is_some_and(|found| {
                // Methods come with their parameters.
                found.split('(').next() == Some(name.as_str())
            })) {
                let to: lsp_types::Location = serde_json::from_value(one["location"].clone())?;
                found.push(LocationLink {
                    origin_selection_range: None,
                    target_uri: to.uri,
                    target_range: to.range,
                    target_selection_range: to.range,
                });
            }
            Ok(found)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{Kind, Markup, Names, Place, assemblies, end_tag, html_items, problem, spot};
    use debugger::outline::{Outline, Type};
    use gpui_kit::component::input::RopeExt as _;
    use lsp_types::Position;
    use ropey::Rope;
    use std::sync::Arc;

    /// The place at `|`.
    fn at(text: &str, html: bool) -> (Place, String, Vec<String>) {
        let offset = text.find('|').unwrap();
        let text = text.replacen('|', "", 1);
        let found = spot(&text, offset, html);
        (found.place, text[found.start..offset].into(), found.around.into_iter().map(|(tag, _)| tag).collect())
    }

    #[test]
    fn finds_places() {
        assert_eq!(at("<a><b/><c>x</c><d|", false), (Place::Tag, "d".into(), vec!["a".into()]));
        assert_eq!(at("<!-- <x> --><a></|", false), (Place::Closing, "".into(), vec!["a".into()]));
        assert_eq!(at("<!-- <x|", false).0, Place::Nothing);
        let place = Place::Attribute { tag: "a".into(), has: vec!["b".into(), "c".into()] };
        assert_eq!(at("<a b='1>' c=\"\" d|", false), (place, "d".into(), Vec::new()));
        let place = Place::Value { tag: "a".into(), attribute: "b".into(), before: "x: y".into() };
        assert_eq!(at("<a b=\"x: y|", false), (place, "y".into(), Vec::new()));
        assert_eq!(at("<p><br>one tw|o", true), (Place::Text, "tw".into(), vec!["p".into()]));
        assert_eq!(at("<p><script>if (a<b) {}</script><i|", true), (Place::Tag, "i".into(), vec!["p".into()]));
        assert_eq!(at("<a><b\n<c>|", false).2, ["a", "c"]);
    }

    #[test]
    fn ends_tags() {
        let end = |text: &str| {
            let offset = text.find('|').unwrap();
            end_tag(&text.replacen('|', "", 1), offset, true)
        };
        assert_eq!(end("<div class=\"a\">|").as_deref(), Some("</div>"));
        assert_eq!(end("<div>|</div>"), None);
        assert_eq!(end("<div><div>|</div>").as_deref(), Some("</div>"));
        for none in ["<br>|", "<a/>|", "</a>|", "a > b >|", "<a b=\"x>|", "<!-- a -->|"] {
            assert_eq!(end(none), None, "{none}");
        }
    }

    #[test]
    fn says_what_is_no_xml() {
        assert_eq!(problem("<?xml version=\"1.0\"?>\n<a b=\"1\"/>"), None);
        let (at, message) = problem("<a>\n  <b></c>\n</a>").unwrap();
        assert_eq!(at.line, 1);
        assert!(message.contains('b') && message.contains('c'), "{message}");
    }

    #[test]
    fn answers_for_razor() {
        let labels = |page: &str, column| {
            let found = html_items(page, Position::new(0, column));
            let items = found["items"].as_array().unwrap().clone();
            items.iter().map(|one| one["label"].as_str().unwrap().to_string()).collect::<Vec<_>>()
        };
        assert!(labels("<bu", 3).contains(&"button".to_string()));
        assert!(labels("<input type=\"", 13).contains(&"checkbox".to_string()));
        assert_eq!(labels("<ul></", 6), ["ul"]);
        assert!(labels("text", 2).is_empty() && labels("", 7).is_empty());
    }

    fn labels(markup: &Markup, text: &str) -> Vec<String> {
        let offset = text.find('|').unwrap();
        let found = markup.offer(&Rope::from(text.replacen('|', "", 1)), offset);
        found.into_iter().map(|one| one.label).collect()
    }

    #[test]
    fn completes_projects_and_xml() {
        let project = Markup::new(Kind::Project, "a.csproj".into());
        assert_eq!(labels(&project, "<Project><PropertyGroup><Nul|"), ["Nullable"]);
        assert_eq!(labels(&project, "<Project><PropertyGroup><Nullable>en|</Nullable>")[0], "enable");
        assert_eq!(labels(&project, "<Project><ItemGroup><PackageReference Include=\"a\" Ver|/>")[0], "Version");
        assert_eq!(project.expansion("Version=\"\"").unwrap().stops, [vec![9..9]]);
        let xml = Markup::new(Kind::Xml, "a.xml".into());
        assert_eq!(labels(&xml, "<list><book title=\"a\"/><b|</list>"), ["book"]);
        assert_eq!(labels(&xml, "<list><book title=\"a\"/><book |</list>"), ["title"]);
        assert_eq!(labels(&xml, "<list><b></|"), ["b"]);
    }

    #[test]
    fn completes_xaml() {
        let one = |space: &str, name: &str, base: &str| Type {
            space: space.into(),
            name: name.into(),
            base: base.into(),
            made: true,
            ..Type::default()
        };
        let pair = |name: &str, kind: &str| (name.to_string(), kind.to_string());
        let mut names = Names::default();
        names.add(Outline {
            assembly: "Ui".into(),
            spaces: vec![pair("http://ui", "Ui")],
            types: vec![
                Type { properties: vec![pair("Width", "System.Double"), pair("Fill", "Ui.Brush")], made: false, ..one("Ui", "Element", "") },
                Type { events: vec!["Click".into()], properties: vec![pair("IsDefault", "System.Boolean"), pair("Mode", "Ui.Mode")], ..one("Ui", "Button", "Ui.Element") },
                Type { attached: vec![pair("Row", "System.Double")], properties: vec![pair("Rows", "Ui.RowCollection")], ..one("Ui", "Grid", "Ui.Element") },
                Type { is_enum: true, values: vec!["One".into(), "Two".into()], ..one("Ui", "Mode", "System.Enum") },
                Type { made: false, values: vec!["Red".into(), "Blue".into()], ..one("Ui", "Brushes", "") },
                one("Shop", "Card", "Ui.Button"),
            ],
        });
        let markup = Markup::new(Kind::Xaml, "none.xaml".into());
        markup.names.replace(Arc::new(names));
        let inside = |text: &str| {
            let start = "<Grid xmlns=\"http://ui\" xmlns:x=\"http://schemas.microsoft.com/winfx/2006/xaml\" xmlns:my=\"clr-namespace:Shop\">";
            labels(&markup, &format!("{start}{text}"))
        };
        assert_eq!(inside("<|"), ["Button", "Grid", "Grid.Fill", "Grid.Rows", "Grid.Width", "my:Card"]);
        assert_eq!(inside("<Button Cl|"), ["Click", "x:Class"]);
        assert_eq!(inside("<my:Card Row|"), ["Grid.Row"]);
        assert_eq!(inside("<Button IsDefault=\"|"), ["False", "True"]);
        assert_eq!(inside("<my:Card Mode=\"T|"), ["Two"]);
        assert_eq!(inside("<Button Fill=\"R|"), ["Red"]);
        assert!(inside("<Button Fill=\"{Sta|").contains(&"StaticResource".to_string()));
        assert_eq!(inside("<Button Fill=\"{StaticResource |}\"/><Brush x:Key=\"Main\"/>"), ["Main"]);
    }

    /// Needs the .NET desktop packs: `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn knows_wpf() {
        let folder = std::env::temp_dir().join(format!("ridercraft-wpf-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let project = folder.join("App.csproj");
        std::fs::write(&project, "<Project><PropertyGroup><UseWPF>true</UseWPF></PropertyGroup></Project>").unwrap();
        assert_eq!(assemblies(&project).len(), 4);
        let markup = Markup::new(Kind::Xaml, folder.join("A.xaml"));
        markup.names.replace(Arc::new(Names::read(&project)));
        std::fs::remove_dir_all(&folder).unwrap();
        let inside = |text: &str| {
            let start = "<Window xmlns=\"http://schemas.microsoft.com/winfx/2006/xaml/presentation\"><Grid>";
            labels(&markup, &format!("{start}{text}"))
        };
        assert_eq!(inside("<Button|")[0], "Button");
        assert!(inside("<Button HorizontalAl|").contains(&"HorizontalAlignment".to_string()));
        assert_eq!(inside("<Button HorizontalAlignment=\"Str|"), ["Stretch"]);
        assert_eq!(inside("<Button Background=\"DarkSlateB|"), ["DarkSlateBlue"]);
        assert!(inside("<Button Grid.|").contains(&"Grid.Row".to_string()));
        assert!(inside("<Button Cli|").contains(&"Click".to_string()));
    }

    #[test]
    fn counts_places_as_editors_do() {
        let markup = Markup::new(Kind::Html, "a.html".into());
        let text = Rope::from("<p>é</p>\n<di");
        let found = markup.offer(&text, text.len());
        let lsp_types::CompletionTextEdit::Edit(edit) = found[0].text_edit.clone().unwrap() else { panic!() };
        assert_eq!(edit.range.end, text.offset_to_position(text.len()));
    }
}
