//! The settings dialog.

use gpui_kit::component::{
    checkbox::Checkbox,
    input::{Input, InputState},
    scroll::ScrollableElement as _,
};

use super::{
    keymap::KeymapEditor, plugins::PluginEditor, snippets::TemplateEditor, sources::SourceEditor, terminal::kinds, *,
};
use crate::{
    inspections::{RULES, Strength},
    offers::{Goal, Offer},
    settings::{Appears, Endings, Look, Strip, Update},
};

actions!([ShowSettings]);

const WIDTH: f32 = 960.;
const HEIGHT: f32 = 640.;
const SIDE: f32 = 250.;
const PREVIEW: &str = "public int Sum(int[] items)\n{\n    return items.Where(i => i != 0 && i >= 1).Sum();\n}";

type Flag = fn(&mut Settings) -> &mut bool;

#[derive(Clone, Copy)]
enum Kind {
    Flag(Flag),
    /// One of `NUMBERS`.
    Number(usize),
    /// One of `TEXTS`.
    Text(usize),
    Appears(Group),
    Update,
    Theme,
    Preview,
    CodeFont,
    Shell,
    Strip,
    Endings,
    /// One of the inspections.
    Inspection(usize),
}

#[derive(Clone, Copy)]
struct Row {
    label: &'static str,
    note: &'static str,
    kind: Kind,
}

const fn row(label: &'static str, note: &'static str, kind: Kind) -> Row {
    Row { label, note, kind }
}

struct Number {
    get: fn(&Settings) -> f32,
    put: fn(&mut Settings, f32),
}

const SIZE: usize = 0;
const LINE: usize = 1;
const MARGIN: usize = 2;
const INDENT: usize = 3;
const IDLE: usize = 4;
const STAYS: usize = 5;
const TERMINAL: usize = 6;
const NUMBERS: [Number; 7] = [
    Number { get: |settings| settings.code_size, put: |settings, to| settings.code_size = to },
    Number { get: |settings| settings.line_height, put: |settings, to| settings.line_height = to },
    Number { get: |settings| settings.margin_at as f32, put: |settings, to| settings.margin_at = to as u32 },
    Number { get: |settings| settings.indent as f32, put: |settings, to| settings.indent = to as u32 },
    Number { get: |settings| settings.idle_save as f32, put: |settings, to| settings.idle_save = to as u32 },
    Number { get: |settings| settings.stays as f32, put: |settings, to| settings.stays = to as u32 },
    Number { get: |settings| settings.terminal_size, put: |settings, to| settings.terminal_size = to },
];

/// Settings that are typed.
const TEXTS: [fn(&mut Settings) -> &mut String; 2] = [|s| &mut s.coverage_only, |s| &mut s.coverage_leave];

struct Section {
    /// What it stands under in the tree.
    under: &'static str,
    name: &'static str,
    rows: &'static [Row],
}

const LOOK: &str = "Appearance & Behavior";
const EDITOR: &str = "Editor";
const TOOLS: &str = "Tools";
const KEYMAP: usize = 3;
const TEMPLATES: usize = 7;
const PLUGINS: usize = 12;
pub(super) const NUGET: usize = SECTIONS.len() - 1;
pub(super) const COVERAGE: usize = NUGET - 1;
const COVERED: &str = "Patterns with a ; between them. Shop.* is about an assembly, a namespace or a type; assembly:, \
namespace: and type: before it say which. file:Migrations/* is about files. * stands for any text, ? for any sign.";

/// The switch for the whole solution, then each inspection.
const INSPECTIONS: [Row; RULES.len() + 1] = {
    let note = "Lists errors and warnings of files that are not open, and finds what is used nowhere.";
    let first = row("Look for problems in the whole solution", note, Kind::Flag(|s| &mut s.solution_wide));
    let mut rows = [first; RULES.len() + 1];
    let mut at = 0;
    while at < RULES.len() {
        rows[at + 1] = row(RULES[at].name, "", Kind::Inspection(at));
        at += 1;
    }
    rows
};

const SECTIONS: &[Section] = &[
    Section {
        under: LOOK,
        name: "Appearance",
        rows: &[
            row("Theme:", "", Kind::Theme),
            row("Show a colour behind the title bar", "", Kind::Flag(|s| &mut s.tint)),
            row("Show where the open file is in the status bar", "", Kind::Flag(|s| &mut s.breadcrumb)),
        ],
    },
    Section {
        under: LOOK,
        name: "System Settings",
        rows: &[
            row("Reopen the last solution on startup", "", Kind::Flag(|s| &mut s.reopen)),
            row(
                "Save files when switching to a different application",
                "Files that another program changed in the meantime are left alone.",
                Kind::Flag(|s| &mut s.autosave),
            ),
            row("Save files after seconds without typing:", "0 leaves that to you.", Kind::Number(IDLE)),
        ],
    },
    Section {
        under: LOOK,
        name: "Notifications",
        rows: &[
            row("Display balloon notifications", "", Kind::Flag(|s| &mut s.balloons)),
            row("Seconds they stay:", "", Kind::Number(STAYS)),
            row(Group::Build.name(), "", Kind::Appears(Group::Build)),
            row(Group::Tests.name(), "", Kind::Appears(Group::Tests)),
            row(Group::Git.name(), "", Kind::Appears(Group::Git)),
            row(Group::Files.name(), "", Kind::Appears(Group::Files)),
            row(Group::Server.name(), "", Kind::Appears(Group::Server)),
            row(Group::Plugins.name(), "", Kind::Appears(Group::Plugins)),
        ],
    },
    Section { under: "", name: "Keymap", rows: &[] },
    Section {
        under: EDITOR,
        name: "General",
        rows: &[
            row("Show line numbers", "", Kind::Flag(|s| &mut s.line_numbers)),
            row("Soft-wrap long lines", "", Kind::Flag(|s| &mut s.soft_wrap)),
            row("Show indent guides", "", Kind::Flag(|s| &mut s.guides)),
            row("Show the right margin", "", Kind::Flag(|s| &mut s.margin)),
            row("Right margin, in columns:", "", Kind::Number(MARGIN)),
            row("Show whitespaces", "", Kind::Flag(|s| &mut s.whitespace)),
            row("Show virtual space at the bottom of the file", "", Kind::Flag(|s| &mut s.beyond)),
            row("Insert the closing bracket or quote", "", Kind::Flag(|s| &mut s.auto_close)),
            row("Show documentation on mouse move", "", Kind::Flag(|s| &mut s.docs)),
            row("Mark the uses of the name at the cursor", "", Kind::Flag(|s| &mut s.mark_same)),
            row("Show a light bulb where code can be fixed or refactored", "", Kind::Flag(|s| &mut s.bulb)),
            row("Show what a refactoring changes before it does", "", Kind::Flag(|s| &mut s.preview_refactorings)),
        ],
    },
    Section {
        under: EDITOR,
        name: "Font",
        rows: &[
            row("Font:", "", Kind::CodeFont),
            row("Size:", "", Kind::Number(SIZE)),
            row("Line height:", "", Kind::Number(LINE)),
            row("Enable ligatures", "", Kind::Flag(|s| &mut s.ligatures)),
            row("Preview", "", Kind::Preview),
        ],
    },
    Section {
        under: EDITOR,
        name: "Inlay Hints",
        rows: &[
            row("Code vision: how often members are used", "", Kind::Flag(|s| &mut s.usages)),
            row("Names of parameters", "", Kind::Flag(|s| &mut s.hints)),
            row("Types of what is declared without one", "", Kind::Flag(|s| &mut s.type_hints)),
        ],
    },
    Section { under: EDITOR, name: "Live Templates", rows: &[] },
    Section { under: EDITOR, name: "Inspection Severity", rows: &INSPECTIONS },
    Section {
        under: EDITOR,
        name: "Code Cleanup",
        rows: &[
            row("Remove usings that are not needed", "", Kind::Flag(|s| &mut s.cleanup.usings)),
            row("Sort usings", "Those of System come first.", Kind::Flag(|s| &mut s.cleanup.sort)),
            row("Remove redundant code", "What the inspections call redundant or empty.", Kind::Flag(|s| &mut s.cleanup.redundant)),
            row(
                "Apply the code style",
                "Qualifiers, modifiers and names as the .editorconfig wants them.",
                Kind::Flag(|s| &mut s.cleanup.style),
            ),
            row("Reformat code", "", Kind::Flag(|s| &mut s.cleanup.format)),
        ],
    },
    Section {
        under: EDITOR,
        name: "Code Style",
        rows: &[
            row("Indent, in columns:", "An .editorconfig wins over these.", Kind::Number(INDENT)),
            row("Use tab characters", "", Kind::Flag(|s| &mut s.tabs)),
            row("Detect and use the indents of existing files", "", Kind::Flag(|s| &mut s.detect_indent)),
            row("Line separator of new files:", "", Kind::Endings),
        ],
    },
    Section {
        under: EDITOR,
        name: "Code Completion",
        rows: &[
            row("Show suggestions as you type", "They always show when asked for.", Kind::Flag(|s| &mut s.complete)),
            row("Show parameter info as you type", "", Kind::Flag(|s| &mut s.signatures)),
        ],
    },
    Section { under: "", name: "Plugins", rows: &[] },
    Section {
        under: "",
        name: "Version Control",
        rows: &[
            row("Highlight modified lines in the gutter", "", Kind::Flag(|s| &mut s.changes)),
            row("Show differences side by side", "", Kind::Flag(|s| &mut s.side_by_side)),
            row("Show the commits before a push", "", Kind::Flag(|s| &mut s.ask_push)),
            row("Update method:", "Merge or rebase, when both sides have commits.", Kind::Update),
        ],
    },
    Section {
        under: "",
        name: "Build, Execution, Deployment",
        rows: &[
            row("Show the output when a build or program starts", "", Kind::Flag(|s| &mut s.show_output)),
            row("Show the problems when a build fails", "", Kind::Flag(|s| &mut s.show_problems)),
        ],
    },
    Section {
        under: TOOLS,
        name: "Actions on Save",
        rows: &[
            row("Remove trailing spaces on:", "The line with the cursor keeps them.", Kind::Strip),
            row("Ensure every saved file ends with a line break", "", Kind::Flag(|s| &mut s.end_line)),
            row("Reformat code", "When you save, not when files are saved by themselves.", Kind::Flag(|s| &mut s.format_on_save)),
            row("Run code cleanup", "Does what the page about it says.", Kind::Flag(|s| &mut s.cleanup_on_save)),
        ],
    },
    Section {
        under: TOOLS,
        name: "Terminal",
        rows: &[row("Shell:", "", Kind::Shell), row("Font size:", "", Kind::Number(TERMINAL))],
    },
    Section {
        under: TOOLS,
        name: "Code Coverage",
        rows: &[
            row("Add new runs to the results there are", "", Kind::Flag(|s| &mut s.coverage_merge)),
            row("Only count:", "", Kind::Text(0)),
            row("Leave out:", COVERED, Kind::Text(1)),
        ],
    },
    // Last, as `NUGET` says.
    Section { under: TOOLS, name: "NuGet Sources and Caches", rows: &[] },
];

pub(super) struct Preferences {
    pub draft: Settings,
    shown: usize,
    search: Entity<InputState>,
    numbers: [Entity<InputState>; NUMBERS.len()],
    texts: [Entity<InputState>; TEXTS.len()],
    pub(super) keys: Entity<KeymapEditor>,
    pub(super) templates: Entity<TemplateEditor>,
    pub(super) plugins: Entity<PluginEditor>,
    pub(super) sources: Entity<SourceEditor>,
    workspace: WeakEntity<Workspace>,
    _typing: Vec<Subscription>,
}

impl Preferences {
    fn new(workspace: WeakEntity<Workspace>, dir: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let draft = Settings::of(cx).clone();
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search settings"));
        let numbers = NUMBERS.each_ref().map(|number| {
            let value = (number.get)(&draft).to_string();
            cx.new(|cx| InputState::new(window, cx).default_value(value))
        });
        let mut typing = vec![cx.subscribe(&search, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                let query = this.query(cx);
                this.keys.update(cx, |keys, cx| keys.look_for(&query, cx));
                if !this.found(this.shown, &query, cx) {
                    this.shown = (0..SECTIONS.len()).find(|at| this.found(*at, &query, cx)).unwrap_or(this.shown);
                }
                cx.notify();
            }
        })];
        for (at, input) in numbers.iter().enumerate() {
            typing.push(cx.subscribe(input, move |this, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change)
                    && let Ok(value) = input.read(cx).value().trim().replace(',', ".").parse()
                {
                    (NUMBERS[at].put)(&mut this.draft, value);
                    cx.notify();
                }
            }));
        }
        let texts = TEXTS.map(|text| {
            let value = text(&mut draft.clone()).clone();
            let input = cx.new(|cx| InputState::new(window, cx).default_value(value));
            typing.push(cx.subscribe(&input, move |this, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    *text(&mut this.draft) = input.read(cx).value().trim().to_string();
                }
            }));
            input
        });
        let templates = cx.new(|cx| TemplateEditor::new(&draft.snippets, window, cx));
        let keys = cx.new(|cx| KeymapEditor::new(draft.keymap, &draft.keys, cx));
        let plugins = cx.new(|cx| PluginEditor::new(&draft, workspace.clone(), window, cx));
        let sources = cx.new(|cx| SourceEditor::new(workspace.clone(), dir, window, cx));
        Self { draft, shown: 0, search, numbers, texts, keys, templates, plugins, sources, workspace, _typing: typing }
    }

    fn query(&self, cx: &App) -> String {
        self.search.read(cx).value().trim().to_lowercase()
    }

    /// Whether what is searched for is on a page.
    fn found(&self, at: usize, query: &str, cx: &App) -> bool {
        let section = &SECTIONS[at];
        let has = |text: &str| text.to_lowercase().contains(query);
        has(section.name)
            || section.rows.iter().any(|row| has(row.label) || has(row.note))
            || at == KEYMAP && self.keys.read(cx).finds(query, cx)
            || at == PLUGINS && self.plugins.read(cx).finds(query, cx)
            || at == NUGET && self.sources.read(cx).finds(query)
    }

    #[cfg(test)]
    pub fn section(&self) -> &'static str {
        SECTIONS[self.shown].name
    }

    #[cfg(test)]
    pub fn search_for(&self, query: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.search.update(cx, |search, cx| {
            search.select_all(window, cx);
            search.replace(query.to_string(), window, cx);
        });
    }

    #[cfg(test)]
    pub fn type_text(&self, at: usize, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.texts[at].update(cx, |input, cx| {
            input.select_all(window, cx);
            input.replace(text.to_string(), window, cx);
        });
    }

    #[cfg(test)]
    pub fn type_size(&self, size: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.numbers[SIZE].update(cx, |input, cx| {
            input.select_all(window, cx);
            input.replace(size.to_string(), window, cx);
        });
    }

    pub(super) fn save(&self, window: &mut Window, cx: &mut App) {
        let mut draft = self.draft.clone();
        draft.snippets = self.templates.read(cx).own();
        (draft.keymap, draft.keys) = (self.keys.read(cx).map, self.keys.read(cx).own());
        draft.plugins = self.plugins.read(cx).on();
        draft.plugin_list = self.plugins.read(cx).market.address(cx);
        self.workspace.update(cx, |this, cx| this.apply_settings(draft, window, cx)).ok();
    }

    fn render_tree(&self, query: &str, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let mut tree = div().id("sections").flex_1().min_h_0().flex().flex_col().overflow_y_scroll();
        let mut under = "";
        for (at, section) in SECTIONS.iter().enumerate().filter(|(at, _)| self.found(*at, query, cx)) {
            if section.under != under {
                under = section.under;
                if !under.is_empty() {
                    tree = tree.child(div().px(px(12.)).py(px(4.)).font_weight(FontWeight::SEMIBOLD).child(under));
                }
            }
            let line = div()
                .id(section.name)
                .mx(px(4.))
                .pl(px(if under.is_empty() { 8. } else { 24. }))
                .py(px(4.))
                .rounded(px(5.))
                .cursor_pointer()
                .when(under.is_empty(), |line| line.font_weight(FontWeight::SEMIBOLD))
                .when(at == self.shown, |line| line.bg(look::SELECTED.rgb()))
                .child(section.name)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.shown = at;
                    this.keys.update(cx, |keys, cx| keys.leave(cx));
                    cx.notify();
                }));
            tree = tree.child(line);
        }
        tree
    }

    fn render_row(&self, at: usize, row: &'static Row, cx: &mut Context<Self>) -> AnyElement {
        let mut draft = self.draft.clone();
        let line = div().flex().items_center().gap(px(10.)).min_h(px(28.));
        let label = |width: f32| div().w(px(width)).flex_none().child(row.label);
        let line = match row.kind {
            Kind::Flag(flag) => {
                let set = cx.listener(move |this, on: &bool, _, cx| {
                    *flag(&mut this.draft) = *on;
                    cx.notify();
                });
                let flag = Checkbox::new(("setting", at)).label(row.label).checked(*flag(&mut draft));
                line.child(flag.on_click(set))
            }
            Kind::Number(number) => {
                let room = if number == IDLE { 270. } else { 180. };
                line.child(label(room)).child(div().w(px(80.)).child(Input::new(&self.numbers[number]).small()))
            }
            Kind::Text(text) => {
                line.child(label(90.)).child(div().flex_1().child(Input::new(&self.texts[text]).small()))
            }
            Kind::CodeFont => {
                let now = Some(self.draft.code_font.clone()).filter(|font| !font.is_empty());
                let shown = now.clone().unwrap_or_else(|| look::CODE_FONT.into());
                let names = |_: &mut Window, cx: &mut App| fonts(cx);
                let choice = self.named(at, shown, now, names, cx, |draft, to| draft.code_font = to);
                line.child(label(60.)).child(choice)
            }
            Kind::Shell => {
                let now = Some(self.draft.shell.clone()).filter(|shell| !shell.is_empty());
                let shown = now.clone().unwrap_or_else(|| "The first one found".into());
                let names = |_: &mut Window, _: &mut App| kinds().into_iter().map(|kind| kind.name).collect();
                let choice = self.named(at, shown, now, names, cx, |draft, to| draft.shell = to);
                line.child(label(180.)).child(choice)
            }
            Kind::Strip => {
                let choices = [("No lines", Strip::Never), ("Modified lines", Strip::Modified), ("All lines", Strip::All)];
                let choice = self.choice(at, self.draft.strip, choices, cx, |draft, to| draft.strip = to);
                line.child(label(180.)).child(choice)
            }
            Kind::Endings => {
                let choices = [
                    ("System-dependent", Endings::System),
                    ("Windows (\\r\\n)", Endings::Crlf),
                    ("Unix and macOS (\\n)", Endings::Lf),
                ];
                let choice = self.choice(at, self.draft.endings, choices, cx, |draft, to| draft.endings = to);
                line.child(label(180.)).child(choice)
            }
            Kind::Appears(group) => {
                let now = self.draft.appears.get(&group).copied().unwrap_or_default();
                let choices = [
                    ("Balloon", Appears::Balloon),
                    ("Only in the list", Appears::List),
                    ("Don't show", Appears::Nowhere),
                ];
                line.child(label(180.)).child(self.choice(at, now, choices, cx, move |draft, to| {
                    draft.appears.insert(group, to);
                }))
            }
            Kind::Theme => {
                let choices = [("Dark", Look::Dark), ("Light", Look::Light), ("Same as the system", Look::System)];
                let choice = self.choice(at, self.draft.theme, choices, cx, |draft, to| draft.theme = to);
                line.child(label(60.)).child(choice)
            }
            Kind::Update => {
                let choices = [
                    ("Ask each time", Update::Ask),
                    ("Merge incoming changes into the current branch", Update::Merge),
                    ("Rebase the current branch on top of incoming changes", Update::Rebase),
                ];
                let choice = self.choice(at, self.draft.update, choices, cx, |draft, to| draft.update = to);
                line.child(label(180.)).child(choice)
            }
            Kind::Inspection(rule) => {
                let rule = &RULES[rule];
                let now = self.draft.inspections.get(rule.id).copied().unwrap_or(rule.usual);
                let choices = [
                    ("Don't show", Strength::Off),
                    ("Hint", Strength::Hint),
                    ("Suggestion", Strength::Suggestion),
                    ("Warning", Strength::Warning),
                    ("Error", Strength::Error),
                ];
                line.child(label(380.)).child(self.choice(at, now, choices, cx, move |draft, to| {
                    match to == rule.usual {
                        true => draft.inspections.remove(rule.id),
                        false => draft.inspections.insert(rule.id.into(), to),
                    };
                }))
            }
            Kind::Preview => {
                let draft = &self.draft;
                let size = draft.code_size.clamp(6., 40.);
                let height = size * draft.line_height.clamp(1., 3.);
                let features = if draft.ligatures { FontFeatures::default() } else { FontFeatures::disable_ligatures() };
                let code = look::code(div(), cx).font_features(features).text_size(px(size)).line_height(px(height.round()));
                let lines = PREVIEW.lines().map(|line| div().whitespace_nowrap().child(line));
                let code = code.w_full().p(px(12.)).overflow_hidden().rounded(px(6.)).border_1();
                let code = if draft.code_font.is_empty() { code.font_family(look::CODE_FONT) } else { code.font_family(draft.code_font.clone()) };
                line.child(code.border_color(cx.theme().border).bg(look::PANEL.rgb()).children(lines))
            }
        };
        let note = div().pl(px(24.)).text_xs().text_color(cx.theme().muted_foreground).child(row.note);
        div().child(line).when(!row.note.is_empty(), |both| both.child(note)).into_any_element()
    }

    fn choice<T: Copy + PartialEq + 'static, F: Fn(&mut Settings, T) + Copy + 'static, const N: usize>(
        &self,
        at: usize,
        now: T,
        choices: [(&'static str, T); N],
        cx: &mut Context<Self>,
        put: F,
    ) -> impl IntoElement + use<T, N, F> {
        let label = choices.iter().find(|(_, value)| *value == now).map_or("", |(label, _)| label);
        let this = cx.entity();
        Button::new(("choice", at)).outline().small().label(label).dropdown_caret(true).dropdown_menu(move |menu, _, _| {
            choices.into_iter().fold(menu, |menu, (label, value)| {
                let this = this.clone();
                menu.item(PopupMenuItem::new(label).checked(value == now).on_click(move |_, _, cx| {
                    this.update(cx, |this, cx| {
                        put(&mut this.draft, value);
                        cx.notify();
                    });
                }))
            })
        })
    }

    /// One of the names that are looked up when the list opens.
    fn named(
        &self,
        at: usize,
        shown: String,
        now: Option<String>,
        names: fn(&mut Window, &mut App) -> Vec<String>,
        cx: &mut Context<Self>,
        put: fn(&mut Settings, String),
    ) -> impl IntoElement + use<> {
        let this = cx.entity();
        Button::new(("choice", at)).outline().small().label(shown).dropdown_caret(true).dropdown_menu(move |menu, window, cx| {
            let menu = menu.scrollable(true).max_h(px(320.));
            names(window, cx).into_iter().fold(menu, |menu, name| {
                let this = this.clone();
                let chosen = now.as_ref() == Some(&name);
                menu.item(PopupMenuItem::new(name.clone()).checked(chosen).on_click(move |_, _, cx| {
                    this.update(cx, |this, cx| {
                        put(&mut this.draft, name.clone());
                        cx.notify();
                    });
                }))
            })
        })
    }
}

/// The fonts in which every letter is as wide as the others.
fn fonts(cx: &App) -> Vec<String> {
    let system = cx.text_system();
    let mut names = system.all_font_names();
    names.push(look::CODE_FONT.into());
    names.retain(|name| {
        let id = system.resolve_font(&font(name.clone()));
        let width = |c| system.advance(id, px(20.), c).ok().map(|size| size.width);
        !name.starts_with(['@', '.']) && width('i').is_some_and(|narrow| Some(narrow) == width('W'))
    });
    names.sort();
    names.dedup();
    names
}

impl Render for Preferences {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let query = self.query(cx);
        let section = &SECTIONS[self.shown];
        let title = match section.under {
            "" => section.name.to_string(),
            under => format!("{under}  ›  {}", section.name),
        };
        let page = div()
            .id(("page", self.shown))
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(4.))
            .children(section.rows.iter().enumerate().map(|(at, row)| self.render_row(at, row, cx)).collect::<Vec<_>>())
            .overflow_y_scrollbar();
        let side = div()
            .w(px(SIDE))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .gap(px(8.))
            .pr(px(8.))
            .border_r_1()
            .border_color(cx.theme().border)
            .child(Input::new(&self.search).small().prefix(icons::SEARCH))
            .child(self.render_tree(&query, cx));
        let room = window.viewport_size().height - px(200.);
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .text_sm()
            .h(px(HEIGHT).min(room))
            .child(
                div().flex_1().min_h_0().flex().child(side).child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .pl(px(16.))
                        .flex()
                        .flex_col()
                        .gap(px(12.))
                        .child(div().font_weight(FontWeight::SEMIBOLD).child(SharedString::from(title)))
                        .child(if self.shown == KEYMAP {
                            div().flex_1().min_h_0().child(self.keys.clone()).into_any_element()
                        } else if self.shown == TEMPLATES {
                            div().flex_1().min_h_0().child(self.templates.clone()).into_any_element()
                        } else if self.shown == PLUGINS {
                            div().flex_1().min_h_0().child(self.plugins.clone()).into_any_element()
                        } else if self.shown == NUGET {
                            div().flex_1().min_h_0().child(self.sources.clone()).into_any_element()
                        } else {
                            page.into_any_element()
                        }),
                ),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(8.))
                    .child(Button::new("accept").primary().small().label("OK").on_click(cx.listener(
                        |this, _, window, cx| {
                            window.close_dialog(cx);
                            this.save(window, cx);
                        },
                    )))
                    .child(
                        Button::new("cancel")
                            .outline()
                            .small()
                            .label("Cancel")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    ),
            )
    }
}

/// The pages and what is on them, to be searched for.
pub(super) fn offers() -> impl Iterator<Item = Offer> {
    SECTIONS.iter().enumerate().flat_map(|(at, section)| {
        let page = match section.under {
            "" => section.name.to_string(),
            under => format!("{under} | {}", section.name),
        };
        let offer = move |name: &'static str, note: String| Offer {
            name: name.trim_end_matches(':').into(),
            note: note.into(),
            keys: None,
            works: true,
            goal: Goal::Settings(at),
        };
        let rows = section.rows.iter().filter(|row| !row.label.is_empty());
        let rows = rows.map(move |row| offer(row.label, format!("Settings | {page}")));
        std::iter::once(offer(section.name, "Settings".into())).chain(rows)
    })
}

impl Workspace {
    pub(super) fn show_settings(&mut self, _: &ShowSettings, window: &mut Window, cx: &mut Context<Self>) {
        self.show_settings_page(0, window, cx);
    }

    pub(super) fn show_settings_page(&mut self, page: usize, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            return;
        }
        let (this, dir) = (cx.entity().downgrade(), self.packages_dir());
        let shown = cx.new(|cx| Preferences { shown: page, ..Preferences::new(this, dir, window, cx) });
        self.preferences = shown.downgrade();
        let opening = Cell::new(true);
        window.open_dialog(cx, move |dialog, window, cx| {
            if opening.replace(false) {
                let search = shown.read(cx).search.clone();
                search.update(cx, |search, cx| search.focus(window, cx));
            }
            let accepted = shown.clone();
            let room = window.viewport_size().width - px(80.);
            dialog
                .title("Settings")
                .w(px(WIDTH).min(room))
                .on_ok(move |_, window, cx| {
                    accepted.update(cx, |shown, cx| shown.save(window, cx));
                    true
                })
                .child(shown.clone())
        });
    }

    /// Takes over the theme, also in what was coloured before.
    pub(super) fn repaint(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        look::repaint(cx);
        for document in &self.documents {
            document.editor.update(cx, |editor, cx| page::tint(editor, cx));
            self.show_stops(document, cx);
            self.paint(document, cx);
        }
        window.refresh();
    }

    /// Takes over what was chosen, everywhere it shows.
    pub(super) fn apply_settings(&mut self, settings: Settings, window: &mut Window, cx: &mut Context<Self>) {
        let wraps = settings.soft_wrap;
        let before = Settings::of(cx).plugins.clone();
        let now = Settings::of(cx);
        let looks = settings.solution_wide != now.solution_wide || settings.inspections != now.inspections;
        settings.set(cx);
        self.sift_coverage(cx);
        keymap::bind(cx);
        self.turn_plugins(&before, window, cx);
        look::resize(cx);
        self.repaint(window, cx);
        for document in &self.documents {
            document.editor.update(cx, |editor, cx| {
                editor.set_soft_wrap(wraps, window, cx);
                page::behave(editor, window, cx);
                editor.refresh_spacers(cx);
                // Asks for the hints again.
                editor.refresh(cx);
            });
        }
        (0..self.documents.len()).for_each(|index| self.indent(index, cx));
        self.peek = None;
        if looks {
            self.analyse(cx);
            self.look_over(cx);
            (0..self.documents.len()).for_each(|index| self.check(index, Duration::ZERO, cx));
        }
        cx.notify();
        window.refresh();
    }
}

#[cfg(test)]
mod tests {
    // Not everything: `test` is something else there.
    use super::{COVERAGE, KEYMAP, NUGET, PLUGINS, SECTIONS, TEMPLATES};

    #[test]
    fn the_keymap_has_its_place() {
        assert_eq!(SECTIONS[KEYMAP].name, "Keymap");
        assert_eq!(SECTIONS[TEMPLATES].name, "Live Templates");
        assert_eq!(SECTIONS[PLUGINS].name, "Plugins");
        assert_eq!(SECTIONS[NUGET].name, "NuGet Sources and Caches");
        assert_eq!(SECTIONS[COVERAGE].name, "Code Coverage");
    }
}
