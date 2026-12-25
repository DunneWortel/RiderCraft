//! The debug panel's memory view: the classes on the program's heap.

use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet},
    rc::Rc,
};

use gpui_kit::component::{
    ActiveTheme as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    input::Input,
};
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::{
    Workspace, button,
    debug::{Row, unfolded, value_line},
    views::{cell, line},
};
use crate::{
    debug::{Class, Variable},
    icons,
    look,
};

/// How many objects are added at once.
const OBJECTS: u64 = 100;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Column {
    Name,
    Count,
    #[default]
    Diff,
    Size,
}

/// A class, and how many more objects of it there are than before.
#[derive(Clone, Debug, PartialEq)]
struct Counted {
    class: Class,
    diff: i64,
}

#[derive(Default)]
pub(super) struct Heap {
    /// None until asked for, at each stop.
    classes: Option<Rc<Vec<Counted>>>,
    /// All that were there when they were last asked for.
    before: Option<Vec<Class>>,
    by: Column,
    /// Whether the least comes first.
    up: bool,
    objects: Option<Objects>,
    loading: bool,
    error: Option<SharedString>,
    _load: Option<gpui_kit::Task<()>>,
}

/// The objects of one class.
struct Objects {
    class: Class,
    found: Vec<Variable>,
    open: HashSet<String>,
    rows: Rc<Vec<Row>>,
}

impl Heap {
    /// Forgets what is only true while the program stands still.
    pub fn go(&mut self) {
        (self.classes, self.objects, self.error) = Default::default();
        self.loading = false;
        self._load = None;
    }

    fn take(&mut self, classes: Vec<Class>) {
        self.classes = Some(Rc::new(compare(self.before.as_deref(), &classes)));
        self.before = Some(classes);
        self.sort();
    }

    fn sort(&mut self) {
        let Some(classes) = &mut self.classes else { return };
        let classes = Rc::make_mut(classes);
        classes.sort_by(|a, b| a.class.name.cmp(&b.class.name));
        match self.by {
            Column::Name => {}
            Column::Count => classes.sort_by_key(|counted| Reverse(counted.class.count)),
            Column::Diff => classes.sort_by_key(|counted| Reverse((counted.diff, counted.class.count))),
            Column::Size => classes.sort_by_key(|counted| Reverse(counted.class.bytes)),
        }
        if self.up {
            classes.reverse();
        }
    }

    #[cfg(test)]
    pub fn text(&self) -> String {
        let classes = self.classes.iter().flat_map(|classes| classes.iter());
        classes.map(|counted| format!("{} {} {:+}", counted.class.name, counted.class.count, counted.diff)).collect::<Vec<_>>().join(", ")
    }

    #[cfg(test)]
    pub fn objects(&self) -> Vec<String> {
        self.objects.iter().flat_map(|objects| objects.rows.iter()).map(|row| row.text()).collect()
    }
}

/// Classes of which nothing is left are listed once more.
fn compare(before: Option<&[Class]>, now: &[Class]) -> Vec<Counted> {
    let Some(before) = before else {
        return now.iter().map(|class| Counted { class: class.clone(), diff: 0 }).collect();
    };
    let mut old: HashMap<&str, &Class> = before.iter().map(|class| (&*class.id, class)).collect();
    let mut found: Vec<Counted> = now
        .iter()
        .map(|class| {
            let old = old.remove(&*class.id).map_or(0, |old| old.count);
            Counted { class: class.clone(), diff: class.count as i64 - old as i64 }
        })
        .collect();
    found.extend(old.into_values().filter(|old| old.count > 0).map(|old| Counted {
        class: Class { count: 0, bytes: 0, ..old.clone() },
        diff: -(old.count as i64),
    }));
    found
}

/// `1,234,567`
pub(super) fn grouped(number: u64) -> String {
    let digits = number.to_string();
    let mut text = String::new();
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            text.push(',');
        }
        text.push(digit);
    }
    text
}

pub(super) fn difference(diff: i64) -> String {
    let sign = match diff {
        0 => "",
        1.. => "+",
        _ => "-",
    };
    format!("{sign}{}", grouped(diff.unsigned_abs()))
}

pub(super) fn number() -> Div {
    div().flex_none().w(px(110.)).flex().justify_end()
}

impl Workspace {
    pub(super) fn load_classes(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.debugger.session.as_mut().filter(|session| session.stopped) else { return };
        let Some(client) = session.client.clone() else { return };
        session.heap.loading = true;
        session.heap.error = None;
        session.heap._load = Some(cx.spawn(async move |this, cx| {
            let answer = client.classes().await;
            this.update(cx, |this, cx| {
                let Some(session) = &mut this.debugger.session else { return };
                session.heap.loading = false;
                match answer {
                    Ok(classes) => session.heap.take(classes),
                    Err(error) => session.heap.error = Some(format!("{error:#}").into()),
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    pub(super) fn open_class(&mut self, class: Class, cx: &mut Context<Self>) {
        let Some(session) = self.debugger.session.as_mut().filter(|session| session.stopped) else { return };
        session.heap.objects =
            Some(Objects { class, found: Vec::new(), open: HashSet::new(), rows: Rc::default() });
        self.more_objects(cx);
    }

    #[cfg(test)]
    pub(super) fn open_class_named(&mut self, name: &str, cx: &mut Context<Self>) {
        let classes = self.debugger.session.as_ref().and_then(|session| session.heap.classes.clone());
        let found = classes.iter().flat_map(|classes| classes.iter()).find(|counted| counted.class.name == name);
        if let Some(counted) = found {
            self.open_class(counted.class.clone(), cx);
        }
    }

    fn more_objects(&mut self, cx: &mut Context<Self>) {
        let Some(session) = &mut self.debugger.session else { return };
        let (Some(client), Some(objects)) = (session.client.clone(), &session.heap.objects) else { return };
        let (id, start) = (objects.class.id.clone(), objects.found.len() as u64);
        session.heap._load = Some(cx.spawn(async move |this, cx| {
            let answer = client.objects(&id, start, OBJECTS).await;
            this.update(cx, |this, cx| {
                match answer {
                    Ok(more) => {
                        let heap = this.debugger.session.as_mut().map(|session| &mut session.heap);
                        let Some(objects) = heap.and_then(|heap| heap.objects.as_mut()) else { return };
                        objects.found.extend(more);
                    }
                    Err(error) => return this.set_status(format!("{error:#}"), cx),
                }
                this.list_objects(cx);
            })
            .ok();
        }));
        cx.notify();
    }

    /// Lists the objects again, with what is unfolded in them.
    fn list_objects(&mut self, cx: &mut Context<Self>) {
        let Some(session) = &mut self.debugger.session else { return };
        let (Some(client), Some(objects)) = (session.client.clone(), &session.heap.objects) else { return };
        let (found, open) = (objects.found.clone(), objects.open.clone());
        session.heap._load = Some(cx.spawn(async move |this, cx| {
            let rows = unfolded(&client, found.into_iter().map(|object| Row::new("", 0, object)).collect(), &open).await;
            this.update(cx, |this, cx| {
                let heap = this.debugger.session.as_mut().map(|session| &mut session.heap);
                if let Some(objects) = heap.and_then(|heap| heap.objects.as_mut()) {
                    objects.rows = Rc::new(rows);
                    cx.notify();
                }
            })
            .ok();
        }));
    }

    pub(super) fn unfold_object(&mut self, row: usize, cx: &mut Context<Self>) {
        let heap = self.debugger.session.as_mut().map(|session| &mut session.heap);
        let Some(objects) = heap.and_then(|heap| heap.objects.as_mut()) else { return };
        let Some(row) = objects.rows.get(row).filter(|row| row.variable.holds()) else { return };
        let path = row.path.clone();
        if !objects.open.remove(&path) {
            objects.open.insert(path);
        }
        self.list_objects(cx);
    }

    fn sort_classes(&mut self, by: Column, cx: &mut Context<Self>) {
        let Some(session) = &mut self.debugger.session else { return };
        let heap = &mut session.heap;
        // Names begin with the first, numbers with the most.
        heap.up = heap.by == by && !heap.up;
        heap.by = by;
        heap.sort();
        cx.notify();
    }

    pub(super) fn render_heap(&self, cx: &Context<Self>) -> AnyElement {
        let quiet = cx.theme().muted_foreground;
        let middle = || div().size_full().flex().items_center().justify_center().gap_1().text_sm().text_color(quiet);
        let Some(session) = &self.debugger.session else { return div().into_any_element() };
        let heap = &session.heap;
        if let Some(objects) = &heap.objects {
            return self.render_objects(objects, cx);
        }
        let body = match &heap.classes {
            _ if !session.stopped => middle().child("The program is running").into_any_element(),
            _ if heap.loading => middle().child("Loading classes…").into_any_element(),
            Some(classes) => self.render_classes(classes, heap, cx),
            None => middle()
                .children(heap.error.clone().map(|error| format!("{error}.")))
                .when(heap.error.is_none(), |line| line.child("No classes loaded."))
                .child(
                    Button::new("load-classes")
                        .link()
                        .small()
                        .label("Load classes")
                        .on_click(cx.listener(|this, _, _, cx| this.load_classes(cx))),
                )
                .into_any_element(),
        };
        div()
            .size_full()
            .min_w_0()
            .flex()
            .flex_col()
            .child(
                div().flex_none().px_2().py_1().child(
                    Input::new(&self.debugger.class_filter).small().prefix(icons::SEARCH),
                ),
            )
            .child(div().flex_1().min_h_0().w_full().child(body))
            .into_any_element()
    }

    fn render_classes(&self, classes: &Rc<Vec<Counted>>, heap: &Heap, cx: &Context<Self>) -> AnyElement {
        let filter = self.debugger.class_filter.read(cx).value().trim().to_lowercase();
        let shown: Vec<usize> =
            (0..classes.len()).filter(|i| classes[*i].class.name.to_lowercase().contains(&filter)).collect();
        let (this, classes) = (cx.entity(), classes.clone());
        let list = uniform_list("classes", shown.len(), move |range, _, cx| {
            let (quiet, theme) = (cx.theme().muted_foreground, cx.theme());
            let row = |i: usize| {
                let (Counted { class, diff }, this) = (&classes[shown[i]], this.clone());
                let open = class.clone();
                line(cx)
                    .id(i)
                    .hover(|row| row.bg(theme.list_hover))
                    .child(div().flex_1().min_w_0().truncate().child(class.name.clone()))
                    .child(number().child(grouped(class.count)))
                    .child(number().when(*diff == 0, |cell| cell.text_color(quiet)).child(difference(*diff)))
                    .child(number().child(grouped(class.bytes)))
                    .on_click(move |event, _, cx| {
                        if event.click_count() > 1 && open.count > 0 {
                            this.update(cx, |this, cx| this.open_class(open.clone(), cx))
                        }
                    })
            };
            range.map(row).collect()
        });
        let head = |label: &'static str, by: Column| {
            let arrow = match heap.up == (by == Column::Name) {
                _ if heap.by != by => "",
                true => " ▾",
                false => " ▴",
            };
            let cell = if by == Column::Name { div().flex_1() } else { number() };
            cell.id(label)
                .cursor_pointer()
                .hover(|cell| cell.text_color(cx.theme().foreground))
                .child(format!("{label}{arrow}"))
                .on_click(cx.listener(move |this, _, _, cx| this.sort_classes(by, cx)))
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .text_sm()
            .child(
                line(cx)
                    .flex_none()
                    .pb_1()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .text_color(cx.theme().muted_foreground)
                    .child(head("Class", Column::Name))
                    .child(head("Count", Column::Count))
                    .child(head("Diff", Column::Diff))
                    .child(head("Size (Bytes)", Column::Size)),
            )
            .child(list.flex_1().min_h_0().w_full())
            .into_any_element()
    }

    fn render_objects(&self, objects: &Objects, cx: &Context<Self>) -> AnyElement {
        let quiet = cx.theme().muted_foreground;
        let (this, rows) = (cx.entity(), objects.rows.clone());
        let list = uniform_list("objects", rows.len(), move |range, _, cx| {
            let row = |i: usize| {
                let this = this.clone();
                value_line(i, &rows[i], cx)
                    .on_click(move |_, _, cx| this.update(cx, |this, cx| this.unfold_object(i, cx)))
            };
            range.map(row).collect()
        });
        let (count, all) = (objects.found.len() as u64, objects.class.count);
        let bar = div()
            .flex_none()
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .pb_1()
            .text_sm()
            .child(button("close-objects", icons::LEFT, "Back to the classes").on_click(cx.listener(
                |this, _, _, cx| {
                    if let Some(session) = &mut this.debugger.session {
                        session.heap.objects = None;
                    }
                    cx.notify();
                },
            )))
            .child(div().min_w_0().truncate().child(format!("Instances of {}", objects.class.name)))
            .child(cell(170.).text_color(quiet).child(format!("Shown: {} / {}", grouped(count), grouped(all))))
            .when(count > 0 && count < all, |bar| {
                bar.child(
                    Button::new("more-objects")
                        .link()
                        .small()
                        .label("Show more")
                        .on_click(cx.listener(|this, _, _, cx| this.more_objects(cx))),
                )
            });
        div()
            .size_full()
            .min_w_0()
            .flex()
            .flex_col()
            .child(bar)
            .child(look::code(list.flex_1().min_h_0().w_full(), cx))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{Class, Heap, difference, grouped};

    #[test]
    fn classes_are_compared_with_the_load_before() {
        let class = |name: &str, count| Class { id: name.into(), name: name.into(), count, bytes: count * 24 };
        let mut heap = Heap::default();
        heap.take(vec![class("A", 2), class("B", 5), class("C", 1)]);
        assert_eq!(heap.text(), "B 5 +0, A 2 +0, C 1 +0");
        heap.go();
        assert_eq!(heap.text(), "");
        heap.take(vec![class("A", 3), class("B", 4), class("D", 7)]);
        assert_eq!(heap.text(), "D 7 +7, A 3 +1, B 4 -1, C 0 -1");
        assert_eq!([0, 999, 1000, 1234567].map(grouped), ["0", "999", "1,000", "1,234,567"]);
        assert_eq!([0, 36, -1200].map(difference), ["0", "+36", "-1,200"]);
    }
}
