//! What is in the data sources, as a tree.

use gpui_kit::component::menu::ContextMenuExt as _;

use super::*;
use crate::database::KeySort;

const ROW: f32 = 24.;
/// Stands between the parts of a row's key, for no name has it.
pub(super) const BETWEEN: char = '\u{1f}';

pub(super) fn key(parts: &[&str]) -> String {
    parts.join(&BETWEEN.to_string())
}

#[derive(Clone, Copy, PartialEq)]
enum Sort {
    Source,
    Schema,
    Table,
    Other,
}

#[derive(Clone)]
struct Row {
    key: String,
    depth: usize,
    sort: Sort,
    icon: Option<icons::Glyph>,
    label: SharedString,
    detail: SharedString,
    /// Whether it is unfolded, if it can be.
    open: Option<bool>,
    wrong: bool,
}

impl Row {
    fn new(key: String, depth: usize, icon: icons::Glyph, label: &str) -> Self {
        let label = label.to_string().into();
        Self { key, depth, sort: Sort::Other, icon: Some(icon), label, detail: "".into(), open: None, wrong: false }
    }

    fn part(&self, at: usize) -> &str {
        self.key.split(BETWEEN).nth(at).unwrap_or_default()
    }
}

impl Databases {
    fn rows(&self) -> Vec<Row> {
        let mut rows = Vec::new();
        for source in &self.sources {
            let open = self.open.contains(&source.id);
            let row = Row::new(source.id.clone(), 0, icons::DATABASE, &source.title());
            rows.push(Row { sort: Sort::Source, detail: source.kind.label().into(), open: Some(open), ..row });
            if !open {
                continue;
            }
            let note = match self.states.get(&source.id) {
                Some(State::Reading) => Some(("Reading…".into(), false)),
                Some(State::Failed(text)) => Some((text.clone(), true)),
                None => None,
            };
            rows.extend(note.map(|(label, wrong)| Row {
                icon: None,
                wrong,
                ..Row::new(key(&[&source.id, "", "note"]), 1, icons::DATABASE, &label)
            }));
            let Some(catalog) = self.catalog(&source.id) else { continue };
            for schema in &catalog.schemas {
                let at = key(&[&source.id, &schema.name]);
                let open = self.open.contains(&at);
                let detail = schema.tables.len().to_string().into();
                let row = Row::new(at.clone(), 1, icons::FOLDER, &schema.name);
                rows.push(Row { sort: Sort::Schema, detail, open: Some(open), ..row });
                let tables = schema.tables.iter().filter(|_| open);
                tables.for_each(|entry| self.table_rows(&at, entry, &mut rows));
            }
        }
        rows
    }

    fn table_rows(&self, schema: &str, entry: &Entry, rows: &mut Vec<Row>) {
        let at = key(&[schema, &entry.name]);
        let open = self.open.contains(&at);
        let icon = if entry.view { icons::VIEW } else { icons::TABLE };
        let detail = if entry.view { "view".into() } else { "".into() };
        rows.push(Row { sort: Sort::Table, detail, open: Some(open), ..Row::new(at.clone(), 2, icon, &entry.name) });
        if !open {
            return;
        }
        let columns = entry.columns.iter().map(|column| {
            let mut detail = column.sort.clone();
            if !column.nullable {
                detail.push_str(" not null");
            }
            if let Some(default) = &column.default {
                detail.push_str(&format!(" default {default}"));
            }
            (icons::PROPERTY, column.name.clone(), detail)
        });
        let keys = entry.keys.iter().map(|one| {
            let columns = one.columns.join(", ");
            let detail = match (&one.to, one.sort) {
                (Some((_, table, to)), _) => format!("{columns} → {table} ({})", to.join(", ")),
                (None, KeySort::Primary) => format!("{columns} (primary)"),
                (None, _) => format!("{columns} (unique)"),
            };
            (icons::KEY, if one.name.is_empty() { columns.clone() } else { one.name.clone() }, detail)
        });
        let indexes = entry.indexes.iter().map(|index| {
            let unique = if index.unique { " (unique)" } else { "" };
            (icons::INDEX, index.name.clone(), format!("{}{unique}", index.columns.join(", ")))
        });
        for (name, leaves) in [
            ("columns", columns.collect::<Vec<_>>()),
            ("keys", keys.collect()),
            ("indexes", indexes.collect()),
        ] {
            if leaves.is_empty() {
                continue;
            }
            let at = key(&[&at, name]);
            let open = self.open.contains(&at);
            let row = Row::new(at.clone(), 3, icons::FOLDER, name);
            rows.push(Row { detail: leaves.len().to_string().into(), open: Some(open), ..row });
            rows.extend(leaves.into_iter().filter(|_| open).map(|(icon, name, detail)| {
                Row { detail: detail.into(), ..Row::new(key(&[&at, &name]), 4, icon, &name) }
            }));
        }
    }
}

impl Workspace {
    fn unfold_node(&mut self, at: &str, window: &mut Window, cx: &mut Context<Self>) {
        cx.notify();
        if self.databases.open.remove(at) {
            return;
        }
        self.databases.open.insert(at.into());
        if self.databases.source(at).is_some() && self.databases.catalog(at).is_none() {
            self.read_source(at, window, cx);
        }
    }

    pub(super) fn render_sources(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let quiet = cx.theme().muted_foreground;
        let this = cx.entity();
        let add = button("database-add", icons::ADD, "New Data Source").dropdown_menu(move |menu: PopupMenu, _, _| {
            Kind::ALL.into_iter().fold(menu, |menu, kind| {
                let this = this.clone();
                menu.item(PopupMenuItem::new(kind.label()).on_click(move |_, window, cx| {
                    this.update(cx, |this, cx| this.edit_source(Source::new(kind), window, cx))
                }))
            })
        });
        let chosen = self.databases.chosen.split(BETWEEN).next().unwrap_or_default().to_string();
        let none = self.databases.source(&chosen).is_none();
        type Do = fn(&mut Workspace, &str, &mut Window, &mut Context<Workspace>);
        let act = |id: &'static str, icon, tooltip: &'static str, act: Do| {
            let chosen = chosen.clone();
            frame::tool(id, icon, 24., tooltip, !none)
                .on_click(cx.listener(move |this, _, window, cx| act(this, &chosen, window, cx)))
        };
        let bar = div()
            .flex_none()
            .h(px(34.))
            .px(px(8.))
            .flex()
            .items_center()
            .gap(px(4.))
            .child(add)
            .child(act("database-refresh", icons::REFRESH, "Refresh", |this, id, window, cx| {
                this.read_source(id, window, cx)
            }))
            .child(act("database-console", icons::CONSOLE, "Open Console", |this, id, window, cx| {
                this.open_console(id, false, window, cx)
            }))
            .child(act("database-edit", icons::EDIT, "Edit Data Source", |this, id, window, cx| {
                let source = this.databases.source(id).cloned();
                source.into_iter().for_each(|source| this.edit_source(source, window, cx))
            }));
        let rows = Rc::new(self.databases.rows());
        let left = div().flex_none().w(px(320.)).h_full().flex().flex_col().border_r_1().border_color(look::FRAME.rgb());
        let left = left.child(bar);
        if rows.is_empty() {
            return left.child(div().p(px(10.)).text_color(quiet).child("Add a data source with + to see what is in it"));
        }
        let list = uniform_list(
            "database-tree",
            rows.len(),
            cx.processor(move |this, range: Range<usize>, _, cx| {
                range.map(|i| this.render_node(i, rows[i].clone(), cx)).collect::<Vec<_>>()
            }),
        );
        left.child(list.track_scroll(&self.databases.scroll).flex_1().min_h_0())
    }

    fn render_node(&self, i: usize, row: Row, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let quiet = cx.theme().muted_foreground;
        let at = row.key.clone();
        let fold = {
            let at = at.clone();
            let icon = if row.open == Some(true) { icons::CHEVRON_DOWN } else { icons::CHEVRON_RIGHT };
            let fold = div().id("fold").debug_selector(|| format!("database-fold-{i}")).flex_none().size(px(16.));
            fold.when(row.open.is_some(), |fold| {
                fold.child(icon.into_element()).on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.unfold_node(&at, window, cx);
                }))
            })
        };
        let node = div()
            .id(("database-row", i))
            .debug_selector(|| format!("database-row-{i}"))
            .w_full()
            .h(px(ROW))
            .pl(px(8. + 14. * row.depth as f32))
            .pr(px(8.))
            .flex()
            .items_center()
            .gap(px(5.))
            .whitespace_nowrap()
            .cursor_pointer()
            .map(|node| match self.databases.chosen == row.key {
                true => node.bg(look::TAB.rgb()),
                false => node.hover(|node| node.bg(cx.theme().list_hover)),
            })
            .child(fold)
            .children(row.icon.map(|icon| icon.into_element()))
            .child(div().flex_none().when(row.wrong, |label| label.text_color(look::ERROR.rgb())).child(row.label.clone()))
            .child(div().flex_1().min_w_0().truncate().text_color(quiet).child(row.detail.clone()));
        let (this, clicked) = (cx.entity().downgrade(), row.clone());
        node.on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
            this.databases.chosen = clicked.key.clone();
            cx.notify();
            match event.click_count() {
                2 if clicked.sort == Sort::Table => {
                    this.open_data(clicked.part(0), clicked.part(1), clicked.part(2), window, cx)
                }
                2 if clicked.open.is_some() => this.unfold_node(&clicked.key, window, cx),
                _ => {}
            }
        }))
        .context_menu(move |menu, _, _| {
            type Do = fn(&mut Workspace, &Row, &mut Window, &mut Context<Workspace>);
            let act = |label: &'static str, act: Do| {
                let (this, row) = (this.clone(), row.clone());
                PopupMenuItem::new(label).on_click(move |_, window, cx| {
                    this.update(cx, |this, cx| act(this, &row, window, cx)).ok();
                })
            };
            let refresh = act("Refresh", |this, row, window, cx| this.read_source(row.part(0), window, cx));
            let copy = act("Copy Name", |_, row, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(row.label.to_string()))
            });
            match row.sort {
                Sort::Source => menu
                    .item(act("Open Console", |this, row, window, cx| this.open_console(row.part(0), false, window, cx)))
                    .item(act("New Console", |this, row, window, cx| this.open_console(row.part(0), true, window, cx)))
                    .item(refresh)
                    .separator()
                    .item(act("Edit…", |this, row, window, cx| {
                        let source = this.databases.source(row.part(0)).cloned();
                        source.into_iter().for_each(|source| this.edit_source(source, window, cx))
                    }))
                    .item(act("Forget Password", |this, row, _, cx| {
                        database::forget(row.part(0));
                        this.set_status("The password is forgotten", cx);
                    }))
                    .item(act("Remove…", |this, row, window, cx| this.remove_source(row.part(0), window, cx))),
                Sort::Table => menu
                    .item(act("Open Data", |this, row, window, cx| {
                        this.open_data(row.part(0), row.part(1), row.part(2), window, cx)
                    }))
                    .item(copy)
                    .item(refresh),
                _ => menu.item(copy).item(refresh),
            }
        })
    }
}
