//! The marketplace on the page of the plugins: what a list at an address of
//! the user's choice offers.

use gpui_kit::component::input::{Input, InputEvent, InputState};

use super::{plugins::PluginEditor, *};
use crate::{
    market::{self, Fetched, Offer},
    plugins::Installed,
};

pub(super) struct Market {
    /// Shows instead of the plugins that are installed.
    pub open: bool,
    pub list: Entity<InputState>,
    pub search: Entity<InputState>,
    pub offers: Vec<Offer>,
    /// The id of the one that is fetched, or nothing for the list itself.
    pub fetching: Option<Option<String>>,
    pub said: Option<SharedString>,
    _typing: Subscription,
}

impl Market {
    pub fn new(list: &str, window: &mut Window, cx: &mut Context<PluginEditor>) -> Self {
        let hint = "https://… of a list of plugins";
        let list = cx.new(|cx| InputState::new(window, cx).placeholder(hint).default_value(list.to_string()));
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search"));
        let typing = cx.subscribe(&search, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        Self { open: false, list, search, offers: Vec::new(), fetching: None, said: None, _typing: typing }
    }

    pub fn address(&self, cx: &App) -> String {
        self.list.read(cx).value().trim().to_string()
    }

    /// Those that the search finds.
    pub fn found(&self, cx: &App) -> Vec<Offer> {
        let text = self.search.read(cx).value();
        self.offers.iter().filter(|offer| offer.matches(&text)).cloned().collect()
    }
}

impl PluginEditor {
    pub fn show_market(&mut self, open: bool, cx: &mut Context<Self>) {
        self.market.open = open;
        // Asks nobody before it is looked at.
        if open && self.market.offers.is_empty() && !self.market.address(cx).is_empty() {
            self.load_list(cx);
        }
        cx.notify();
    }

    pub fn load_list(&mut self, cx: &mut Context<Self>) {
        if self.market.fetching.is_some() {
            return;
        }
        let address = self.market.address(cx);
        (self.market.fetching, self.market.said) = (Some(None), None);
        cx.notify();
        let work = cx.background_spawn(async move { market::list(&address) });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            this.update(cx, |this, cx| {
                this.market.fetching = None;
                this.market.offers.clear();
                match result {
                    Ok((offers, wrong)) => {
                        this.market.said = (wrong > 0).then(|| format!("{wrong} entries of the list cannot be used.").into());
                        this.market.offers = offers;
                    }
                    Err(error) => this.market.said = Some(format!("The list was not loaded: {error:#}").into()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Fetches a plugin, and asks before it is installed.
    pub fn fetch(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(offer) = self.market.offers.iter().find(|offer| offer.id == id).cloned() else { return };
        if self.market.fetching.is_some() {
            return;
        }
        (self.market.fetching, self.market.said) = (Some(Some(offer.id.clone())), None);
        cx.notify();
        let work = cx.background_spawn(async move { market::fetch(&offer) });
        cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            this.update_in(cx, |this, window, cx| {
                this.market.fetching = None;
                match result {
                    Ok(fetched) => this.ask_install(fetched, window, cx),
                    Err(error) => this.market.said = Some(format!("Not installed: {error:#}").into()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn ask_install(&mut self, fetched: Fetched, window: &mut Window, cx: &mut Context<Self>) {
        let plugin = &fetched.plugin;
        let (title, yes) = match Installed::of(cx).get(&plugin.id) {
            Some(old) => (format!("Update {} from {} to {}?", plugin.name, old.version, plugin.version), "Update"),
            None => (format!("Install {} {}?", plugin.name, plugin.version), "Install"),
        };
        let may = plugin.may().join("\n• ");
        let question = format!("Its checksum is the one in the list. Once it is turned on, it may:\n• {may}");
        let this = cx.entity();
        self.workspace
            .update(cx, |workspace, cx| {
                workspace.confirm(PromptLevel::Warning, &title, &question, yes, window, cx, move |_, _, cx| {
                    // Not from within the workspace, which it changes.
                    cx.defer(move |cx| this.update(cx, |this, cx| this.take(&fetched, cx)));
                });
            })
            .ok();
    }

    /// Installs what was fetched. An update stays on if it was.
    fn take(&mut self, fetched: &Fetched, cx: &mut Context<Self>) {
        let id = &fetched.plugin.id;
        let was = self.on.contains(id);
        self.install(fetched.folder(), cx);
        let there = Installed::of(cx).get(id).is_some_and(|plugin| plugin.version == fetched.plugin.version);
        if was && there {
            self.on.insert(id.clone());
            self.said = Some(format!("{} is updated. It starts again after OK.", fetched.plugin.name).into());
        }
    }

    /// Installed, or the marketplace.
    pub(super) fn render_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let installed = Installed::of(cx);
        let updates = self.market.offers.iter().filter(|offer| installed.get(&offer.id).is_some_and(|one| offer.updates(one)));
        let label = match updates.count() {
            0 => "Marketplace".to_string(),
            some => format!("Marketplace ({some} to update)"),
        };
        let tab = |id: &'static str, label: String, open: bool| {
            let button = Button::new(id).small().label(label);
            let button = if self.market.open == open { button.primary() } else { button.ghost() };
            button.on_click(cx.listener(move |this, _, _, cx| this.show_market(open, cx)))
        };
        let tabs = [tab("installed-tab", "Installed".into(), false), tab("market-tab", label, true)];
        div().flex().flex_none().gap(px(6.)).children(tabs)
    }

    fn render_offer(&self, at: usize, offer: &Offer, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let quiet = cx.theme().muted_foreground;
        let old = Installed::of(cx).get(&offer.id);
        let label = match old {
            None => "Install…",
            Some(old) if offer.updates(old) => "Update…",
            Some(_) => "Remove…",
        };
        let remove = label == "Remove…";
        let busy = self.market.fetching.as_ref().is_some_and(|one| one.as_ref() == Some(&offer.id));
        let id = offer.id.clone();
        let act = Button::new(("offer-act", at)).outline().xsmall().label(label).loading(busy);
        let act = act.disabled(self.market.fetching.is_some()).on_click(cx.listener(move |this, _, window, cx| {
            if remove {
                this.shown = Some(id.clone());
                this.ask_remove(window, cx);
            } else {
                this.fetch(&id, window, cx);
            }
        }));
        let had = old.filter(|old| offer.updates(old)).map(|old| format!("{} is installed", old.version));
        let by = (!offer.author.is_empty()).then(|| format!("by {}", offer.author));
        div()
            .debug_selector(|| format!("offer-{at}"))
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .px(px(8.))
            .py(px(4.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .flex()
                            .gap(px(8.))
                            .child(offer.title().to_string())
                            .child(div().text_color(quiet).child(offer.version.clone()))
                            .children([by, had].into_iter().flatten().map(|text| div().text_color(quiet).child(text))),
                    )
                    .child(div().text_color(quiet).child(offer.description.clone())),
            )
            .child(act)
    }

    pub(super) fn render_market(&self, cx: &mut Context<Self>) -> AnyElement {
        let quiet = cx.theme().muted_foreground;
        let found = self.market.found(cx);
        let loading = self.market.fetching == Some(None);
        let none = found.is_empty().then(|| {
            let text = match (loading, self.market.offers.is_empty()) {
                (true, _) => "Loading…",
                (_, false) => "Nothing was found.",
                _ => "Enter the address of a list of plugins and load it. There is no public one.",
            };
            div().p(px(8.)).text_color(quiet).child(text)
        });
        let rows: Vec<_> = found.iter().enumerate().map(|(at, offer)| self.render_offer(at, offer, cx)).collect();
        let load = Button::new("load-list").outline().small().label("Load").disabled(self.market.fetching.is_some());
        let address = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .child("List:")
            .child(div().flex_1().child(Input::new(&self.market.list).small()))
            .child(load.on_click(cx.listener(|this, _, _, cx| this.load_list(cx))));
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(self.render_tabs(cx))
            .child(address)
            .child(Input::new(&self.market.search).small().prefix(icons::SEARCH))
            .child(
                div()
                    .id("offers")
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .p(px(4.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(cx.theme().border)
                    .overflow_y_scroll()
                    .children(rows)
                    .children(none),
            )
            .children(self.market.said.clone().map(|said| div().flex_none().child(said)))
            .into_any_element()
    }
}
