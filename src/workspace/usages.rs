//! The panel with the usages of a symbol, as a tree that folds.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    rc::Rc,
};

use gpui_kit::component::{
    ActiveTheme as _, Selectable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    input::RopeExt as _,
};
use gpui_kit::prelude::*;
use gpui_kit::{Context, FontWeight, HighlightStyle, SharedString, StyledText, UniformList, div, px, uniform_list};
use ropey::Rope;

use super::{Panel, Workspace};
use crate::{
    find::Match,
    icons, inspections, look,
    usages::{self, Group, Kind, Levels, Row, Usage},
};

/// How far a level of the tree is moved in.
const STEP: f32 = 18.;

/// Places that have to do with one symbol.
pub struct Usages {
    /// Such as "Usages of Greet".
    pub title: SharedString,
    pub list: Rc<Vec<Match>>,
    /// What each place is used for and where it belongs.
    uses: Vec<Usage>,
    /// There are kinds to group by.
    sorted: bool,
    folded: HashSet<Vec<Group>>,
    pub rows: Rc<Vec<Row>>,
    /// The place that was opened last.
    opened: Option<usize>,
}

impl Usages {
    fn arrange(&mut self, levels: Levels) {
        let levels = Levels { kind: levels.kind && self.sorted, ..levels };
        self.rows = Rc::new(usages::rows(&self.uses, levels, &self.folded));
    }
}

/// What the places are used for, by their texts.
pub(super) fn kinds(list: &[Match], texts: &HashMap<PathBuf, Rope>) -> Vec<Kind> {
    let mut kinds = Vec::with_capacity(list.len());
    for places in list.chunk_by(|a, b| a.path == b.path) {
        let path = &places[0].path;
        let sharp = path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("cs"));
        let read = texts.get(path).filter(|_| sharp).and_then(|text| {
            let source = text.to_string();
            Some((text, inspections::parse(&source)?, source))
        });
        kinds.extend(places.iter().map(|place| {
            let Some((text, tree, source)) = &read else { return Kind::Other };
            let line = text.slice_line(place.at.line as usize);
            let column = line.utf16_to_byte_idx((place.at.character as usize).min(line.len_utf16()));
            let start = text.line_start_offset(place.at.line as usize) + column;
            usages::kind(tree, source, start..start + place.hit.len())
        }));
    }
    usages::settle(&mut kinds);
    kinds
}

impl Workspace {
    /// Lists places in the panel, by their kinds if they have some.
    pub(super) fn show_usages(&mut self, title: String, list: Vec<Match>, kinds: Option<Vec<Kind>>) {
        let sorted = kinds.is_some();
        let kinds = kinds.unwrap_or_else(|| vec![Kind::Other; list.len()]);
        let project = |path: &Path| self.project_of(path).map(|project| project.name.clone()).unwrap_or_default();
        let uses = list
            .iter()
            .zip(kinds)
            .map(|(place, kind)| Usage { kind, project: project(&place.path), path: place.path.clone() })
            .collect();
        let mut found = Usages {
            title: title.into(),
            list: Rc::new(list),
            uses,
            sorted,
            folded: HashSet::new(),
            rows: Rc::default(),
            opened: None,
        };
        found.arrange(self.levels);
        self.usages = Some(found);
        self.panel = Some(Panel::Usages);
    }

    fn arrange_usages(&mut self, cx: &mut Context<Self>) {
        let levels = self.levels;
        if let Some(found) = &mut self.usages {
            found.arrange(levels);
        }
        cx.notify();
    }

    fn fold_usages(&mut self, group: &Vec<Group>, cx: &mut Context<Self>) {
        if let Some(found) = &mut self.usages
            && !found.folded.remove(group)
        {
            found.folded.insert(group.clone());
        }
        self.arrange_usages(cx);
    }

    /// Folds the outermost groups, or shows everything.
    fn fold_all_usages(&mut self, fold: bool, cx: &mut Context<Self>) {
        if let Some(found) = &mut self.usages {
            let outer = found.rows.iter().filter_map(|row| match row {
                Row::Group { path, .. } if fold && path.len() == 1 => Some(path.clone()),
                _ => None,
            });
            found.folded = outer.collect();
        }
        self.arrange_usages(cx);
    }

    /// The switches for what the usages are grouped by.
    pub(super) fn render_usage_bar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        type Level = fn(&mut Levels) -> &mut bool;
        let levels = self.levels;
        let switch = |id: &'static str, label, tooltip, on: bool, level: Level| {
            Button::new(id)
                .debug_selector(move || id.into())
                .ghost()
                .small()
                .label(label)
                .tooltip(tooltip)
                .selected(on)
                .on_click(cx.listener(move |this, _, _, cx| {
                    let on = level(&mut this.levels);
                    *on = !*on;
                    this.arrange_usages(cx);
                }))
        };
        let fold = |id, label, fold: bool| {
            Button::new(id).ghost().small().label(label).on_click(cx.listener(move |this, _, _, cx| {
                this.fold_all_usages(fold, cx)
            }))
        };
        let sorted = self.usages.as_ref().is_some_and(|found| found.sorted);
        div()
            .flex()
            .items_center()
            .gap_1()
            .px_2()
            .pb_1()
            .child(div().px_1().text_sm().text_color(cx.theme().muted_foreground).child("Group by"))
            .when(sorted, |bar| {
                bar.child(switch("by-kind", "Kind", "What the usage does", levels.kind, |levels| &mut levels.kind))
            })
            .child(switch("by-project", "Project", "Group by project", levels.project, |levels| &mut levels.project))
            .child(switch("by-file", "File", "Group by file", levels.file, |levels| &mut levels.file))
            .child(div().w(px(1.)).h(px(16.)).mx_1().bg(look::EDGE.rgb()))
            .child(fold("unfold-usages", "Expand All", false))
            .child(fold("fold-usages", "Collapse All", true))
    }

    pub(super) fn render_usages(&self, cx: &Context<Self>) -> UniformList {
        let Some(found) = &self.usages else { return uniform_list("usages", 0, |_, _, _| Vec::<gpui_kit::Div>::new()) };
        let (rows, list, opened) = (found.rows.clone(), found.list.clone(), found.opened);
        // Without files as groups, each row says its own.
        let names = !self.levels.file;
        let this = cx.entity();
        uniform_list("usages", rows.len(), move |range, _, cx| {
            let theme = cx.theme();
            let style = HighlightStyle {
                color: Some(theme.primary),
                font_weight: Some(FontWeight::SEMIBOLD),
                ..Default::default()
            };
            let quiet = theme.muted_foreground;
            let line = |at: usize, depth: usize| {
                div()
                    .id(at)
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .pl(px(12. + STEP * depth as f32))
                    .pr_3()
                    .whitespace_nowrap()
                    .cursor_pointer()
                    .hover(|row| row.bg(theme.list_hover))
            };
            let row = |at: usize| match &rows[at] {
                Row::Group { path, count, folded } => {
                    let group = path.last().expect("a group is in itself");
                    let icon = match group {
                        Group::Kind(_) => None,
                        Group::Project(_) => Some(icons::PROJECT),
                        Group::File(path) => Some(icons::file(path)),
                    };
                    let (this, path) = (this.clone(), path.clone());
                    line(at, path.len() - 1)
                        .debug_selector(|| format!("usages-{}", group.title()))
                        .child(if *folded { icons::CHEVRON_RIGHT } else { icons::CHEVRON_DOWN })
                        .children(icon)
                        .child(div().when(icon.is_none(), |e| e.font_weight(FontWeight::SEMIBOLD)).child(group.title()))
                        .child(div().text_color(quiet).child(format!("{count} usage{}", if *count == 1 { "" } else { "s" })))
                        .on_click(move |_, _, cx| this.update(cx, |this, cx| this.fold_usages(&path, cx)))
                }
                Row::Usage { index, depth } => {
                    let (index, this) = (*index, this.clone());
                    let found = &list[index];
                    let number = found.at.line + 1;
                    let file = found.path.file_name().unwrap_or_default().to_string_lossy();
                    let place = if names { format!("{file}:{number}") } else { number.to_string() };
                    let text = StyledText::new(found.line.clone()).with_highlights([(found.hit.clone(), style)]);
                    line(at, *depth)
                        .when(opened == Some(index), |row| row.bg(theme.list_active))
                        .child(
                            div()
                                .flex_none()
                                .w(px(if names { 180. } else { 40. }))
                                .truncate()
                                .text_color(quiet)
                                .child(place),
                        )
                        .child(look::code(div(), cx).child(text))
                        .on_click(move |_, window, cx| {
                            this.update(cx, |this, cx| {
                                let Some(found) = &mut this.usages else { return };
                                found.opened = Some(index);
                                let Some(place) = found.list.get(index).cloned() else { return };
                                this.open_file(&place.path, Some(place.at), window, cx);
                            })
                        })
                }
            };
            range.map(row).collect()
        })
    }
}
