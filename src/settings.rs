//! What the user can choose, kept in a file between runs.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use gpui_kit::{App, BorrowAppContext as _, Global};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::{inspections::Strengths, keymaps::Keymap, snippets::Snippet};

/// What a notification is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Group {
    Build,
    Tests,
    Git,
    Files,
    Server,
    Plugins,
}

impl Group {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Build => "Build and run",
            Self::Tests => "Unit tests",
            Self::Git => "Version control",
            Self::Files => "Files",
            Self::Server => "C# support",
            Self::Plugins => "Plugins",
        }
    }
}

/// Where a notification appears.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Appears {
    /// Over the window for a while, and in the list.
    #[default]
    Balloon,
    List,
    Nowhere,
}

/// Which spaces at the end of lines go when a file is saved.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Strip {
    Never,
    /// Those of lines that changed.
    #[default]
    Modified,
    All,
}

/// How the lines of new files end.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Endings {
    #[default]
    System,
    Crlf,
    Lf,
}

impl Endings {
    pub fn crlf(self) -> bool {
        match self {
            Self::System => cfg!(windows),
            Self::Crlf => true,
            Self::Lf => false,
        }
    }
}

/// Dark or light.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Look {
    #[default]
    Dark,
    Light,
    /// As the system has it.
    System,
}

/// How commits of others are brought into a branch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Update {
    #[default]
    Ask,
    Merge,
    Rebase,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub theme: Look,
    /// The colour behind the title bar.
    pub tint: bool,
    /// Where the open file is, in the status bar.
    pub breadcrumb: bool,
    /// Opens the last solution at the start.
    pub reopen: bool,
    /// Saves files when another program is switched to.
    pub autosave: bool,
    /// Saves files after so many seconds without typing, unless it is 0.
    pub idle_save: u32,
    /// The font of code; the one that came with the program if it is empty.
    pub code_font: String,
    pub code_size: f32,
    /// In sizes of the font.
    pub line_height: f32,
    pub ligatures: bool,
    pub line_numbers: bool,
    pub soft_wrap: bool,
    pub guides: bool,
    pub margin: bool,
    pub margin_at: u32,
    /// Shows spaces and tabs.
    pub whitespace: bool,
    /// Scrolls past the last line.
    pub beyond: bool,
    /// Adds the closing bracket or quote.
    pub auto_close: bool,
    /// How deep code is where neither an `.editorconfig` nor the file tells.
    pub indent: u32,
    pub tabs: bool,
    pub detect_indent: bool,
    pub endings: Endings,
    /// Lists completions while typing, not only when asked.
    pub complete: bool,
    /// Shows the parameters of a call while typing it.
    pub signatures: bool,
    /// Shows the documentation of what the mouse rests on.
    pub docs: bool,
    pub strip: Strip,
    /// Ends files with a line break when they are saved.
    pub end_line: bool,
    pub format_on_save: bool,
    pub cleanup_on_save: bool,
    /// The shell that new terminals run; the first one found if it is empty.
    pub shell: String,
    pub terminal_size: f32,
    /// How often members are used, above them.
    pub usages: bool,
    /// Names of parameters, between the code.
    pub hints: bool,
    /// The types of what is declared without one.
    pub type_hints: bool,
    /// What changed since the last commit, beside the code.
    pub changes: bool,
    pub update: Update,
    pub side_by_side: bool,
    /// Shows what a rename or a fix changes before it does.
    pub preview_refactorings: bool,
    /// The light bulb, where something can be fixed or refactored.
    pub bulb: bool,
    /// Marks the other uses of the name at the cursor.
    pub mark_same: bool,
    /// Lists the commits before they are pushed.
    pub ask_push: bool,
    pub show_output: bool,
    pub show_problems: bool,
    /// Live templates that are not as they came.
    pub snippets: Vec<Snippet>,
    pub keymap: Keymap,
    /// The keys of commands that do not have those of the keymap.
    pub keys: BTreeMap<String, Vec<String>>,
    /// Where the list of plugins to install is; there is no public one.
    pub plugin_list: String,
    /// The ids of the plugins that are turned on.
    pub plugins: BTreeSet<String>,
    pub balloons: bool,
    /// How many seconds they stay.
    pub stays: u32,
    pub appears: BTreeMap<Group, Appears>,
    /// Looks for problems in all files, not only in open ones.
    pub solution_wide: bool,
    /// How much an inspection matters, where that is not as usual.
    pub inspections: Strengths,
    /// What a code cleanup does.
    pub cleanup: Cleanup,
    /// Adds a new run with coverage to the results there are.
    pub coverage_merge: bool,
    /// Patterns of the code that counts, all of it if there are none, and
    /// of what is left out.
    pub coverage_only: String,
    pub coverage_leave: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Cleanup {
    pub format: bool,
    pub usings: bool,
    pub sort: bool,
    pub redundant: bool,
    pub style: bool,
}

impl Default for Cleanup {
    fn default() -> Self {
        Self { format: true, usings: true, sort: true, redundant: true, style: false }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: Look::Dark,
            tint: true,
            breadcrumb: true,
            reopen: true,
            autosave: true,
            idle_save: 0,
            code_font: String::new(),
            code_size: 13.,
            line_height: 1.7,
            ligatures: false,
            line_numbers: true,
            soft_wrap: false,
            guides: true,
            margin: true,
            margin_at: 120,
            whitespace: false,
            beyond: true,
            auto_close: true,
            indent: 4,
            tabs: false,
            detect_indent: true,
            endings: Endings::System,
            complete: true,
            signatures: true,
            docs: true,
            strip: Strip::Modified,
            end_line: false,
            format_on_save: false,
            cleanup_on_save: false,
            shell: String::new(),
            terminal_size: 13.,
            usages: true,
            hints: true,
            type_hints: true,
            changes: true,
            update: Update::Ask,
            side_by_side: true,
            preview_refactorings: false,
            bulb: true,
            mark_same: true,
            ask_push: true,
            show_output: true,
            show_problems: true,
            snippets: Vec::new(),
            keymap: Keymap::default(),
            keys: BTreeMap::new(),
            plugins: BTreeSet::new(),
            plugin_list: String::new(),
            balloons: true,
            stays: 10,
            appears: BTreeMap::new(),
            solution_wide: true,
            inspections: Strengths::new(),
            cleanup: Cleanup::default(),
            coverage_merge: false,
            coverage_only: String::new(),
            coverage_leave: String::new(),
        }
    }
}

impl Global for Settings {}

impl Settings {
    /// Reads the file, if that was not done yet.
    pub fn start(cx: &mut App) {
        if !cx.has_global::<Self>() {
            let mut settings: Self = read("settings.json").unwrap_or_default();
            settings.limit();
            cx.set_global(settings);
        }
    }

    pub fn of(cx: &App) -> &Self {
        cx.global()
    }

    pub fn set(mut self, cx: &mut App) {
        self.limit();
        write("settings.json", &self);
        cx.update_global(|settings: &mut Self, _| *settings = self);
    }

    /// Keeps numbers that someone typed into the file within what can be shown.
    fn limit(&mut self) {
        let within = |value: f32, from: f32, to: f32, usual| if value.is_finite() { value.clamp(from, to) } else { usual };
        self.code_size = within(self.code_size, 6., 40., 13.);
        self.line_height = within(self.line_height, 1., 3., 1.7);
        self.margin_at = self.margin_at.clamp(1, 1000);
        self.terminal_size = within(self.terminal_size, 6., 40., 13.);
        self.indent = self.indent.clamp(1, 16);
        self.idle_save = self.idle_save.min(3600);
        self.stays = self.stays.clamp(1, 600);
    }

    pub fn appears(&self, group: Group) -> Appears {
        match self.appears.get(&group).copied().unwrap_or_default() {
            Appears::Balloon if !self.balloons => Appears::List,
            appears => appears,
        }
    }
}

/// The solution that was open last.
pub fn last_solution() -> Option<PathBuf> {
    read::<PathBuf>("last.json").filter(|path| path.is_file())
}

pub fn opened(solution: &Path) {
    write("last.json", &solution);
}

/// Where the app keeps something of its own.
pub fn file(name: &str) -> Option<PathBuf> {
    // Tests neither depend on what the user chose nor change it.
    if cfg!(test) { None } else { Some(dirs::data_local_dir()?.join("RiderCraft").join(name)) }
}

pub fn read<T: DeserializeOwned>(name: &str) -> Option<T> {
    let text = std::fs::read(file(name)?).ok()?;
    serde_json::from_slice(&text).inspect_err(|error| log::warn!("{name}: {error}")).ok()
}

pub fn write<T: Serialize>(name: &str, value: &T) {
    let Some(path) = file(name) else { return };
    let text = serde_json::to_vec_pretty(value).expect("plain values");
    let done = path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::write(&path, text));
    if let Err(error) = done {
        log::warn!("{}: {error}", path.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_the_file_lacks_is_as_usual() {
        let mut read: Settings = serde_json::from_str(
            r#"{"code_size": 400, "appears": {"git": "list", "tests": "nowhere"}, "of a later version": 1}"#,
        )
        .unwrap();
        read.limit();
        assert_eq!(read.code_size, 40.);
        assert!(read.line_numbers);
        assert_eq!(read.appears(Group::Git), Appears::List);
        assert_eq!(read.appears(Group::Build), Appears::Balloon);
        read.balloons = false;
        assert_eq!(read.appears(Group::Build), Appears::List);
        assert_eq!(read.appears(Group::Tests), Appears::Nowhere);
        let again: Settings = serde_json::from_str(&serde_json::to_string(&read).unwrap()).unwrap();
        assert_eq!(again, read);
    }
}
