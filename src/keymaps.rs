//! Ready-made keymaps. Each only says where it differs from the one that the
//! commands come with, which is that of Visual Studio.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Keymap {
    #[default]
    VisualStudio,
    IntelliJ,
    ReSharper,
    VsCode,
}

/// A command, and its keys with a comma and a space between them.
type Row = (&'static str, &'static str);

/// `secondary` is Cmd on macOS and Ctrl elsewhere.
const INTELLIJ: &[Row] = &[
    // There it is Shift twice, which is no key here.
    ("SearchEverywhere", ""),
    ("GoToType", "secondary-n"),
    ("GoToFile", "secondary-shift-n"),
    ("GoToSymbol", "secondary-alt-shift-n"),
    ("ReplaceInFiles", "secondary-shift-r"),
    ("CloseTab", "secondary-f4"),
    ("Build", "secondary-f9"),
    ("BuildProject", "secondary-shift-f9"),
    ("Run", "shift-f10"),
    ("Debug", "shift-f9, f9"),
    ("Stop", "secondary-f2"),
    ("RunTestsHere", "ctrl-shift-f10"),
    ("EditConfigurations", "alt-shift-f10"),
    ("AttachToProcess", "secondary-alt-f5"),
    ("ToggleBreakpoint", "secondary-f8"),
    ("StepOver", "f8"),
    ("StepInto", "f7"),
    ("StepOut", "shift-f8"),
    ("RunToCursor", "alt-f9"),
    ("ShowCommit", "secondary-k"),
    ("UpdateProject", "secondary-t"),
    ("NextChange", "secondary-alt-shift-down"),
    ("PreviousChange", "secondary-alt-shift-up"),
    ("ParameterInfo", "secondary-p"),
    ("GoToDefinition", "secondary-b"),
    ("GoToImplementation", "secondary-alt-b"),
    ("FindUsages", "alt-f7"),
    ("FileMembers", "secondary-f12"),
    ("Rename", "shift-f6"),
    ("FormatFile", "secondary-alt-l"),
    ("CommentLines", "secondary-/"),
    ("MoveLinesUp", "alt-shift-up"),
    ("MoveLinesDown", "alt-shift-down"),
    ("SelectNextOccurrence", "alt-j"),
    ("SelectAllOccurrences", "secondary-alt-shift-j"),
    ("ExtendSelection", "secondary-w"),
    ("ShrinkSelection", "secondary-shift-w"),
    ("ShowHover", "ctrl-q"),
    ("RenameFile", "shift-f6"),
    ("CallHierarchy", "ctrl-alt-h"),
    ("ToggleBookmark", "f11"),
    ("ShowBookmarks", "shift-f11"),
];

/// What is not the same there on macOS.
const INTELLIJ_MAC: &[Row] = &[
    ("GoToType", "cmd-o"),
    ("GoToFile", "cmd-shift-o"),
    ("GoToSymbol", "cmd-alt-o"),
    ("CloseTab", "cmd-w"),
    ("Run", "ctrl-r"),
    ("Debug", "ctrl-d, f9"),
    ("RunTestsHere", "ctrl-shift-r"),
    ("DebugTestsHere", "ctrl-shift-d"),
    ("EditConfigurations", "ctrl-alt-r"),
    ("ShowSettings", "cmd-,"),
    ("SelectNextOccurrence", "ctrl-g"),
    ("SelectAllOccurrences", "ctrl-cmd-g"),
    ("ExtendSelection", "alt-up"),
    ("ShrinkSelection", "alt-down"),
    ("ShowHover", "f1"),
    ("ToggleBookmark", "f3"),
    ("ShowBookmarks", "cmd-f3"),
];

/// The scheme of ReSharper that is like IntelliJ; its other one is like Visual
/// Studio's. Running and debugging are left to Visual Studio.
const RESHARPER: &[Row] = &[
    ("SearchEverywhere", "secondary-n"),
    ("GoToFile", "secondary-shift-n"),
    ("GoToSymbol", "secondary-alt-shift-n"),
    ("CloseTab", "secondary-f4"),
    ("Test", "ctrl-t ctrl-l"),
    ("RunTestsHere", "ctrl-t ctrl-r"),
    ("DebugTestsHere", "ctrl-t ctrl-d"),
    ("NextErrorInSolution", "alt-f12"),
    ("PreviousErrorInSolution", "alt-shift-f12"),
    ("ShowTerminal", "ctrl-`"),
    ("ParameterInfo", "secondary-p"),
    ("GoToDefinition", "secondary-b, f12"),
    ("GoToImplementation", "secondary-alt-shift-b"),
    ("FindUsages", "alt-f7"),
    ("FileMembers", "secondary-f12"),
    ("Rename", "f2"),
    ("FormatFile", "secondary-alt-l"),
    ("CleanUp", "secondary-alt-f"),
    ("MoveLinesUp", "secondary-alt-shift-up"),
    ("MoveLinesDown", "secondary-alt-shift-down"),
    ("ExtendSelection", "secondary-w"),
    ("ShrinkSelection", "secondary-shift-w"),
    ("ShowHover", "ctrl-q"),
];

const VS_CODE: &[Row] = &[
    ("SearchEverywhere", ""),
    ("GoToFile", "secondary-p"),
    ("GoToSymbol", "secondary-t"),
    ("FindAction", "secondary-shift-p, f1"),
    ("OpenSolution", "secondary-k secondary-o"),
    ("Back", "alt-left"),
    ("Forward", "alt-right"),
    ("SaveAll", "secondary-k s"),
    ("CloseTab", "secondary-w, secondary-f4"),
    ("CloseAllTabs", "secondary-k secondary-w"),
    ("SplitRight", "secondary-\\"),
    ("NextSplitter", "secondary-k secondary-right"),
    ("PreviousSplitter", "secondary-k secondary-left"),
    ("MoveToOppositeGroup", "secondary-alt-right"),
    ("Pause", "f6"),
    ("Test", "secondary-; a"),
    ("RunTestsHere", "secondary-; c"),
    ("DebugTestsHere", "secondary-; secondary-c"),
    ("NextErrorInSolution", "f8"),
    ("PreviousErrorInSolution", "shift-f8"),
    ("ShowCommit", "ctrl-shift-g"),
    ("NextChange", "alt-f5"),
    ("PreviousChange", "alt-shift-f5"),
    ("ShowTerminal", "ctrl-`"),
    ("ShowSettings", "secondary-,"),
    ("ParameterInfo", "secondary-shift-space"),
    ("FileMembers", "secondary-shift-o"),
    ("ToggleCodeActions", "secondary-., alt-enter"),
    ("Rename", "f2"),
    ("FormatFile", "alt-shift-f"),
    ("CommentLines", "secondary-/, secondary-k secondary-c"),
    ("CommentBlock", "alt-shift-a"),
    ("DuplicateLines", "alt-shift-down"),
    ("SelectNextOccurrence", "secondary-d"),
    ("SelectAllOccurrences", "secondary-shift-l"),
    ("ExtendSelection", "alt-shift-right"),
    ("ShrinkSelection", "alt-shift-left"),
    ("ShowHover", "secondary-k secondary-i"),
    ("CallHierarchy", "alt-shift-h"),
];

const VS_CODE_MAC: &[Row] = &[
    ("Back", "ctrl--"),
    ("Forward", "ctrl-_"),
    ("SaveAll", "cmd-alt-s"),
    ("CloseTab", "cmd-w"),
    ("ExtendSelection", "ctrl-shift-cmd-right"),
    ("ShrinkSelection", "ctrl-shift-cmd-left"),
];

impl Keymap {
    pub const ALL: [Self; 4] = [Self::VisualStudio, Self::IntelliJ, Self::ReSharper, Self::VsCode];

    pub fn name(self) -> &'static str {
        match self {
            Self::VisualStudio => "Visual Studio",
            Self::IntelliJ => "IntelliJ IDEA",
            Self::ReSharper => "ReSharper (IntelliJ scheme)",
            Self::VsCode => "Visual Studio Code",
        }
    }

    /// The commands whose keys are not those of Visual Studio.
    pub fn changes(self, mac: bool) -> HashMap<&'static str, Vec<String>> {
        let (all, on_mac): (&[Row], &[Row]) = match self {
            Self::VisualStudio => (&[], &[]),
            Self::IntelliJ => (INTELLIJ, INTELLIJ_MAC),
            Self::ReSharper => (RESHARPER, &[]),
            Self::VsCode => (VS_CODE, VS_CODE_MAC),
        };
        let rows = all.iter().chain(on_mac.iter().filter(|_| mac));
        let keys = |keys: &str| keys.split(", ").filter(|keys| !keys.is_empty()).map(String::from).collect();
        rows.map(|(command, text)| (*command, keys(text))).collect()
    }
}

/// Whether both cannot work in one place: they are the same, or the one is how
/// the other starts.
pub fn clash(a: &str, b: &str) -> bool {
    a.split(' ').zip(b.split(' ')).all(|(a, b)| a == b)
}

#[cfg(test)]
mod tests {
    use super::{Keymap, clash};

    #[test]
    fn keys_clash_with_their_beginning() {
        assert!(clash("ctrl-k", "ctrl-k ctrl-d") && clash("ctrl-k ctrl-d", "ctrl-k") && clash("f5", "f5"));
        assert!(!clash("ctrl-k ctrl-c", "ctrl-k ctrl-d") && !clash("ctrl-k", "ctrl-l"));
    }

    #[test]
    fn keys_are_split_and_macos_has_some_of_its_own() {
        let code = Keymap::VsCode.changes(false);
        assert_eq!(code["ToggleCodeActions"], ["secondary-.", "alt-enter"]);
        assert_eq!(code["ShowSettings"], ["secondary-,"]);
        assert!(code["SearchEverywhere"].is_empty());
        assert_eq!(Keymap::IntelliJ.changes(false)["Run"], ["shift-f10"]);
        assert_eq!(Keymap::IntelliJ.changes(true)["Run"], ["ctrl-r"]);
        assert!(Keymap::VisualStudio.changes(true).is_empty());
    }
}
