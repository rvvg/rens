//! The main window: the top bar, the hotbar, the catalog and the open clusters.

mod catalog;

use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime};

use gpui_kit::component::{TitleBar, WindowExt as _};
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants};
use gpui_kit::component::dialog::DialogButtonProps;
use gpui_kit::component::menu::{ContextMenuExt, DropdownMenu, PopupMenu, PopupMenuItem};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::notification::Notification;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::prelude::*;
use gpui_kit::*;
use rens_core::format;
use rens_core::state::{HOTBAR_CELLS, Hotbar, HotbarEntity, HotbarItem, LastPage, Preferences};
use rens_core::theme::Themes;
use tracing::warn;

use crate::commands::{self, Command, OpenedPalette, Palette};
use crate::cluster::{ClusterPane, PageLeft, display_name};
use crate::list::ListEvent;
use self::catalog::{Catalog, general, web_link};
use crate::dock::Dock;
use crate::forms::{AddCluster, ClusterForm, Done};
use crate::import::ImportPage;
use crate::overview::OpenSettings;
use crate::preferences::PreferencesPage;
use crate::store::{Notice, Update, store};
use crate::theme::pal;
use crate::ui::{self, px};

const HOTBAR_WIDTH: f32 = 75.;

/// The cell that the user drags.
struct HotbarDrag(usize);

/// The name of the cluster, next to the pointer during a drag.
struct DragName(String);

impl Render for DragName {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        div().px(px(8.)).py(px(4.)).rounded(px(3.)).bg(p.primary).text_color(white()).child(self.0.clone())
    }
}

type Act = Box<dyn Fn(&mut Shell, &mut Window, &mut Context<Shell>)>;

#[derive(Clone, PartialEq)]
pub enum Page {
    Catalog,
    AddCluster,
    /// Terminals without a cluster.
    Terminal,
    Cluster(String),
    Settings(String),
    /// The settings of the app.
    Preferences,
    Welcome,
    Import,
}

impl Page {
    /// What the next start of Rens opens. `None`: the page before this one.
    fn kept(&self) -> Option<LastPage> {
        let (name, cluster) = match self {
            Self::Catalog | Self::AddCluster => ("", ""),
            Self::Terminal => ("terminal", ""),
            Self::Cluster(id) => ("cluster", id.as_str()),
            Self::Settings(id) => ("settings", id.as_str()),
            Self::Preferences => ("preferences", ""),
            Self::Welcome => ("welcome", ""),
            Self::Import => return None,
        };
        Some(LastPage { name: name.into(), cluster: cluster.into() })
    }

    fn of(last: &LastPage) -> Self {
        match last.name.as_str() {
            "terminal" => Self::Terminal,
            "cluster" => Self::Cluster(last.cluster.clone()),
            "settings" => Self::Settings(last.cluster.clone()),
            "preferences" => Self::Preferences,
            "welcome" => Self::Welcome,
            _ => Self::Catalog,
        }
    }
}

/// A page, and for a cluster the page inside it.
type Place = (Page, Option<String>);

pub struct Shell {
    page: Page,
    /// The page of the last run, while its cluster is not known and the user stays in the catalog.
    last: Option<Page>,
    back: Vec<Place>,
    forward: Vec<Place>,
    clusters: HashMap<String, Entity<ClusterPane>>,
    search: Entity<InputState>,
    catalog: Catalog,
    /// The page with fields that is open, so its text stays while it is drawn again.
    form: Option<AnyView>,
    /// The shells go on when the user leaves their page.
    terminals: Option<Entity<Dock>>,
    /// The pointer is at the edge that shows a hidden hotbar.
    hotbar_shown: bool,
    /// The settings, the themes and the accent of the cluster that the windows show now.
    palette: Option<OpenedPalette>,
    style: Option<(Preferences, Rc<Themes>, String)>,
    _subscriptions: Vec<Subscription>,
}

impl Shell {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        crate::commands::set_main(window, cx);
        crate::repositories::forget(cx);
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search...").clean_on_escape());
        let _subscriptions = vec![
            // On macOS the app goes on when its window is closed.
            cx.on_release(|this, cx| this.stop(cx)),
            cx.on_app_quit(|this, cx| {
                this.stop(cx);
                // It waits a short time for the pods and the shells that must end in the clusters.
                rens_core::cli::finish();
                async {}
            }),
            // Escape closes the details, unless a field, a menu, a dialog or a terminal used the key.
            cx.observe_keystrokes(|this, event, window, cx| {
                if this.page == Page::Preferences && event.action.is_none() && event.keystroke.key == "escape" {
                    this.step(true, window, cx);
                    return;
                }
                if this.page == Page::Catalog && event.action.is_none() && event.keystroke.key == "escape" {
                    this.show_details(None, cx);
                }
                if let Page::Cluster(id) = &this.page
                    && event.action.is_none()
                    && event.keystroke.key == "escape"
                    && let Some(pane) = this.clusters.get(id)
                {
                    pane.update(cx, |pane, cx| pane.ask_close_drawer(window, cx));
                }
            }),
            cx.observe_window_bounds(window, |_, window, cx| {
                if let Some(place) = crate::place::now(window, cx) {
                    store(cx).update(cx, |store, cx| store.keep_window(place, cx));
                }
            }),
            cx.observe_in(&store(cx), window, |this, _, window, cx| {
                this.open_last(window, cx);
                this.restyle(cx);
                cx.notify();
            }),
            cx.subscribe_in(&store(cx), window, |_, _, Notice(text, is_problem), window, cx| {
                let text = text.clone();
                window.push_notification(if *is_problem { Notification::warning(text).autohide(false) } else { Notification::info(text) }, cx);
            }),
            cx.subscribe(&cx.entity(), |this, _, event, cx| {
                if matches!(event, ListEvent::Close) {
                    this.show_details(None, cx);
                }
            }),
            cx.observe_window_appearance(window, |this, _, cx| {
                this.style = None;
                this.restyle(cx);
                cx.notify();
            }),
            cx.subscribe(&search, |_, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
        ];
        cx.spawn_in(window, async move |this, cx| {
            let mut last = (Instant::now(), SystemTime::now());
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let now = (Instant::now(), SystemTime::now());
                let awake = slept(now.0 - last.0, now.1.duration_since(last.1).unwrap_or_default());
                last = now;
                let ticked = this.update_in(cx, |this: &mut Self, window, cx| {
                    this.check_links(cx);
                    for pane in this.clusters.values() {
                        pane.update(cx, |pane, cx| {
                            pane.check_link(awake, window, cx);
                            pane.check_forwards(window, cx);
                        });
                    }
                    if let Page::Cluster(id) = &this.page
                        && let Some(pane) = this.clusters.get(id)
                    {
                        pane.update(cx, |pane, cx| pane.tick(window, cx));
                        if pane.read(cx).trouble().is_some() {
                            // The seconds until the next try.
                            cx.notify();
                        }
                    }
                });
                if ticked.is_err() {
                    return;
                }
            }
        })
        .detach();
        let state = &store(cx).read(cx).state;
        let (is_first, last) = (state.first_start, Page::of(&state.last_page));
        let mut this = Self { page: Page::Catalog, last: Some(last), back: Vec::new(), forward: Vec::new(), clusters: HashMap::new(), search, catalog: Catalog::default(), form: None, terminals: None, hotbar_shown: false, palette: None, style: None, _subscriptions };
        if is_first {
            this.show(Page::Import, window, cx);
            (this.page, this.last) = (Page::Import, None);
        }
        this.open_last(window, cx);
        this
    }

    /// Goes on where the user was in the last run. The kubeconfigs are read after the window opens, so a cluster can come later.
    fn open_last(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(page) = self.last.clone() else { return };
        self.go(page, window, cx);
        // Without the cluster the user stays in the catalog.
        if store(cx).read(cx).is_read {
            self.last = None;
        }
    }

    fn stop(&mut self, cx: &mut App) {
        for pane in self.clusters.values() {
            pane.update(cx, |pane, cx| pane.stop(cx));
        }
        if let Some(dock) = &self.terminals {
            dock.update(cx, |dock, _| dock.stop());
        }
    }

    /// Loads the page of the cluster again.
    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Page::Cluster(id) = &self.page
            && let Some(pane) = self.clusters.get(id)
        {
            pane.update(cx, |pane, cx| pane.reload(window, cx));
        }
    }

    pub fn open_cluster_page(&mut self, id: &str, page: String, window: &mut Window, cx: &mut Context<Self>) {
        self.go(Page::Cluster(id.to_owned()), window, cx);
        if let Some(pane) = self.clusters.get(id) {
            pane.update(cx, |pane, cx| pane.navigate(page, window, cx));
        }
    }

    pub fn open_palette(&mut self, hint: &'static str, commands: Vec<Command>, window: &mut Window, cx: &mut Context<Self>) {
        // A second palette takes the place of the first one.
        let before = self.palette.take().map_or_else(|| window.focused(cx), |(_, _, before)| before);
        self.palette = Some((Palette::open(commands, window, cx), hint, before));
        cx.notify();
    }

    pub fn close_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((_, _, before)) = self.palette.take() {
            match before {
                Some(before) => window.focus(&before, cx),
                None => window.blur(cx),
            }
            cx.notify();
        }
    }

    /// All that the palette offers on this page.
    pub fn commands(&self, cx: &App) -> Vec<Command> {
        let mut out = vec![
            Command::new("Catalog: Open", |shell, window, cx| shell.go(Page::Catalog, window, cx)),
            Command::new("Preferences: Open", |shell, window, cx| shell.go(Page::Preferences, window, cx)),
            Command::new("Clusters: Search ...", |shell, window, cx| {
                let store = store(cx).read(cx);
                let mut all: Vec<_> = store.entries.iter().map(|e| (display_name(&store.settings(&e.id).preferences.cluster_name, e), e.id.clone())).collect();
                all.sort_by(|a, b| rens_core::model::natural(&a.0, &b.0));
                let all = all.into_iter().map(|(name, id)| Command::new(name, move |shell, window, cx| shell.go(Page::Cluster(id.clone()), window, cx))).collect();
                shell.open_palette("Activate cluster ...", all, window, cx);
            }),
        ];
        let open = if let Page::Cluster(id) = &self.page { self.clusters.get(id).map(|pane| pane.read(cx)) } else { None };
        if let Some(pane) = open {
            let (id, own) = (pane.entry.id.clone(), pane.entry.id.clone());
            let name = display_name(&store(cx).read(cx).settings(&id).preferences.cluster_name, &pane.entry);
            out.push(Command::new(format!("KubernetesCluster/{name}: View Settings"), move |shell, window, cx| shell.go(Page::Settings(id.clone()), window, cx)));
            if pane.is_ready() {
                out.push(Command::new("Cluster: Open terminal", move |shell, window, cx| {
                    if let Some(pane) = shell.clusters.get(&own) {
                        pane.update(cx, |pane, cx| pane.open_shell(window, cx));
                    }
                }));
            }
        }
        out.push(Command::new("Terminal: Open", |shell, window, cx| shell.go(Page::Terminal, window, cx)));
        type Act = fn(&mut Shell, &str, &mut Window, &mut Context<Shell>);
        let hotbars = |title: &str, hint: &'static str, act: Act| {
            Command::new(title, move |shell, window, cx| {
                let all = store(cx).read(cx).state.hotbars.iter().enumerate().map(|(ix, hotbar)| {
                    let id = hotbar.id.clone();
                    Command::new(format!("{}: {}", ix + 1, hotbar.name), move |shell, window, cx| act(shell, &id, window, cx))
                });
                let all = all.collect();
                shell.open_palette(hint, all, window, cx);
            })
        };
        out.push(hotbars("Hotbar: Switch ...", "Switch to hotbar", |_, id, _, cx| {
            store(cx).update(cx, |store, cx| store.change(cx, |state| id.clone_into(&mut state.active_hotbar_id)));
        }));
        out.push(Command::new("Hotbar: Add Hotbar ...", |shell, window, cx| {
            shell.add_hotbar(cx);
            shell.rename_hotbar(&active_hotbar(cx), window, cx);
        }));
        if store(cx).read(cx).state.hotbars.len() > 1 {
            out.push(hotbars("Hotbar: Remove Hotbar ...", "Remove hotbar", |shell, id, window, cx| shell.remove_hotbar(id, window, cx)));
        }
        out.push(hotbars("Hotbar: Rename Hotbar ...", "Rename hotbar", |shell, id, window, cx| shell.rename_hotbar(id, window, cx)));
        out.extend(open.into_iter().flat_map(ClusterPane::commands));
        out
    }

    fn render_welcome(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let link = |title: &'static str, icon: &'static str, page: Page| {
            div()
                .id(title)
                .flex()
                .items_center()
                .gap(px(12.))
                .py(px(8.))
                .cursor_pointer()
                .role(Role::Button)
                .aria_label(title)
                .text_color(p.primary)
                .on_click(cx.listener(move |this, _, window, cx| this.go(page.clone(), window, cx)))
                .child(ui::material(icon, ui::ICON))
                .child(title)
                .child(ui::material("navigate_next", ui::ICON_SMALL))
                .test_support()
        };
        div().size_full().flex().items_center().justify_center().child(
            div()
                .w(px(340.))
                .flex()
                .flex_col()
                .gap(px(12.))
                .child(div().text_size(px(24.)).text_color(p.text_color_accent).child("Welcome to Rens!"))
                .child("The contexts of your kubeconfig files are in the catalog. You can add more files and folders there, or paste a kubeconfig.")
                .child(link("Import from Kubeconfig, Freelens or OpenLens", "file_download", Page::Import))
                .child(link("Browse Clusters in Catalog", "view_list", Page::Catalog))
                .child(link("Open a Terminal", "terminal", Page::Terminal)),
        )
    }

    pub fn go(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        if self.page != page && self.show(page.clone(), window, cx) {
            let left = self.leave(page, cx);
            self.back.push(left);
            self.forward.clear();
            cx.notify();
        }
    }

    /// Connects to the cluster of the page if that is needed. `false` means that the cluster is gone.
    fn show(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.form = None;
        let id = match page {
            Page::Catalog | Page::Welcome => return true,
            Page::Terminal => {
                let dock = self.terminals.get_or_insert_with(|| cx.new(|cx| Dock::new(None, cx))).clone();
                dock.update(cx, |dock, cx| dock.want_shell(window, cx));
                return true;
            }
            Page::AddCluster => {
                let form = cx.new(|cx| AddCluster::new(window, cx));
                self._subscriptions.push(cx.subscribe_in(&form, window, |this, _, _: &Done, window, cx| this.go(Page::Catalog, window, cx)));
                self.form = Some(form.into());
                return true;
            }
            Page::Settings(id) => {
                let Some(entry) = store(cx).read(cx).entry(&id).cloned() else { return false };
                self.form = Some(cx.new(|cx| ClusterForm::new(entry, window, cx)).into());
                return true;
            }
            Page::Import => {
                let form = cx.new(ImportPage::new);
                self._subscriptions.push(cx.subscribe_in(&form, window, |this, _, _: &Done, window, cx| this.go(Page::Catalog, window, cx)));
                self.form = Some(form.into());
                return true;
            }
            Page::Preferences => {
                let form = cx.new(|cx| PreferencesPage::new(window, cx));
                self._subscriptions.push(cx.subscribe_in(&form, window, |this, _, _: &Done, window, cx| this.step(true, window, cx)));
                self.form = Some(form.into());
                return true;
            }
            Page::Cluster(id) => id,
        };
        if !self.clusters.contains_key(&id) {
            let Some(entry) = store(cx).read(cx).entry(&id).cloned() else { return false };
            let pane = cx.new(|cx| ClusterPane::new(entry, window, cx));
            // The hotbar shows whether the cluster is connected.
            self._subscriptions.push(cx.observe(&pane, |_, _, cx| cx.notify()));
            let own = id.clone();
            self._subscriptions.push(cx.subscribe(&pane, move |this, _, PageLeft(page), cx| {
                this.back.push((Page::Cluster(own.clone()), Some(page.clone())));
                this.forward.clear();
                cx.notify();
            }));
            let own = id.clone();
            self._subscriptions.push(cx.subscribe_in(&pane, window, move |this, _, place: &OpenSettings, window, cx| {
                this.go(Page::Settings(own.clone()), window, cx);
                if let Some(Ok(form)) = this.form.clone().map(AnyView::downcast::<ClusterForm>) {
                    form.read(cx).show(*place);
                }
            }));
            self.clusters.insert(id, pane);
        }
        true
    }

    /// Sets the page and returns the place where the user was.
    fn leave(&mut self, page: Page, cx: &mut App) -> Place {
        let inner = if let Page::Cluster(id) = &self.page { self.clusters.get(id).map(|c| c.read(cx).page().to_owned()) } else { None };
        self.last = None;
        if let Some(kept) = page.kept().filter(|kept| *kept != store(cx).read(cx).state.last_page) {
            store(cx).update(cx, |store, cx| store.change(cx, |state| state.last_page = kept));
        }
        let left = std::mem::replace(&mut self.page, page);
        self.restyle(cx);
        (left, inner)
    }

    /// Shows the theme, the sizes and the fonts of the settings, if they are new.
    fn restyle(&mut self, cx: &mut App) {
        let store = store(cx).read(cx);
        let accent = if let Page::Cluster(id) = &self.page { store.settings(id).preferences.accent_color } else { String::new() };
        let new = (store.state.preferences.clone(), store.themes(), accent);
        if self.style.as_ref().is_some_and(|old| old.0 == new.0 && Rc::ptr_eq(&old.1, &new.1) && old.2 == new.2) {
            return;
        }
        if let Err(error) = crate::theme::load(&new.0, &new.2, cx) {
            warn!(%error, "cannot load the theme");
        }
        self.style = Some(new);
        cx.refresh_windows();
    }

    pub fn step(&mut self, back: bool, window: &mut Window, cx: &mut Context<Self>) {
        while let Some((page, inner)) = if back { self.back.pop() } else { self.forward.pop() } {
            if self.show(page.clone(), window, cx) {
                let left = self.leave(page.clone(), cx);
                if back { self.forward.push(left) } else { self.back.push(left) }
                if let (Page::Cluster(id), Some(inner)) = (page, inner)
                    && let Some(pane) = self.clusters.get(&id)
                    && pane.read(cx).page() != inner
                {
                    pane.update(cx, |pane, cx| pane.open_page(inner, window, cx));
                }
                return cx.notify();
            }
        }
    }

    fn toggle_pin(&self, id: &str, cx: &mut Context<Self>) {
        let cluster = store(cx).read(cx).entry(id).map(|e| e.context.clone());
        let page = general(id).map(|(_, name, _)| name.to_owned());
        let source = if page.is_some() { "app" } else { "local" };
        let name = cluster.or(page).or_else(|| web_link(id, cx).map(|l| l.name));
        store(cx).update(cx, |store, cx| {
            store.change(cx, |state| {
                let Some(hotbar) = state.active_hotbar() else { return };
                let pinned = |i: &Option<HotbarItem>| i.as_ref().is_some_and(|i| i.entity.uid == id);
                if let Some(item) = hotbar.items.iter_mut().find(|i| pinned(i)) {
                    *item = None;
                    return;
                }
                let Some(name) = name else { return };
                let entity = HotbarEntity { uid: id.to_owned(), name, source: Some(source.into()) };
                let item = Some(HotbarItem { entity });
                match hotbar.items.iter_mut().find(|i| i.is_none()) {
                    Some(cell) => *cell = item,
                    None => hotbar.items.push(item),
                }
            });
        });
    }

    fn disconnect(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.clusters.remove(id);
        if self.page == Page::Cluster(id.to_owned()) {
            self.go(Page::Catalog, window, cx);
        }
        cx.notify();
    }

    /// The user wants to disconnect. Text that is not saved needs a question first.
    fn ask_disconnect(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let lost = self.unsaved(id, cx);
        if lost.is_empty() {
            return self.disconnect(id, window, cx);
        }
        let (this, id) = (cx.entity().downgrade(), id.to_owned());
        ui::ask_discard(format!("The text is not saved: {}", lost.join(", ")), window, cx, move |window, cx| _ = this.update(cx, |this, cx| this.disconnect(&id, window, cx)));
    }

    fn unsaved(&self, id: &str, cx: &App) -> Vec<String> {
        self.clusters.get(id).map(|pane| pane.read(cx).unsaved(cx)).unwrap_or_default()
    }

    /// Asks, then deletes a cluster from the catalog.
    fn delete_cluster(&self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let store = store(cx).read(cx);
        let Some(entry) = store.entry(id).cloned() else { return };
        let name = display_name(&store.settings(id).preferences.cluster_name, &entry);
        let mut text = "The cluster itself does not change. Rens forgets its settings for this cluster.".to_owned();
        text += &if store.owns_file_of(&entry) {
            " Its pasted kubeconfig is deleted, and that cannot be undone.".to_owned()
        } else {
            format!(" The context {} stays in {}. You can restore the cluster in Preferences, Kubernetes.", entry.context, entry.path.display())
        };
        let lost = self.unsaved(id, cx);
        if !lost.is_empty() {
            text += &format!("\nThe text is not saved: {}", lost.join(", "));
        }
        let (this, text) = (cx.entity().downgrade(), SharedString::from(text));
        window.open_alert_dialog(cx, move |dialog, _, _| {
            let (this, entry) = (this.clone(), entry.clone());
            let props = DialogButtonProps::default().ok_text("Delete").ok_variant(ButtonVariant::Danger).show_cancel(true);
            dialog.title(format!("Delete the cluster {name} from the catalog?")).description(text.clone()).button_props(props).on_ok(move |_, window, cx| {
                _ = this.update(cx, |shell, cx| {
                    // The open cluster and the page of its settings would write the settings again.
                    shell.disconnect(&entry.id, window, cx);
                    if shell.page == Page::Settings(entry.id.clone()) {
                        shell.go(Page::Catalog, window, cx);
                    }
                    crate::store::store(cx).update(cx, |store, cx| store.remove_cluster(&entry, cx));
                });
                true
            })
        });
    }

    /// The menu of a cluster in the hotbar and in the catalog.
    fn thing_menu(&self, id: &str, cx: &mut Context<Self>) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
        let (this, id) = (cx.entity().downgrade(), id.to_owned());
        move |menu, _, cx| {
            let Some(shell) = this.upgrade() else { return menu };
            let connected = shell.read(cx).clusters.contains_key(&id);
            let store = store(cx).read(cx);
            let entry = store.entry(&id).cloned();
            let pinned = store.state.hotbars.iter().find(|h| h.id == store.state.active_hotbar_id).is_some_and(|h| h.items.iter().flatten().any(|i| i.entity.uid == id));
            let item = |title: &'static str, act: Act| {
                let this = this.clone();
                PopupMenuItem::new(title).on_click(move |_, window, cx| _ = this.update(cx, |shell, cx| act(shell, window, cx)))
            };
            let (settings, own) = (id.clone(), id.clone());
            let (details, link, cluster) = (id.clone(), id.clone(), id.clone());
            menu.when(shell.read(cx).page == Page::Catalog, |menu| menu.item(item("View Details", Box::new(move |shell, _, cx| shell.show_details(Some(details.clone()), cx)))))
                .when(entry.is_some(), |menu| menu.item(item("Settings", Box::new(move |shell, window, cx| shell.go(Page::Settings(settings.clone()), window, cx)))))
                .when(connected, |menu| menu.item(item("Disconnect", Box::new(move |shell, window, cx| shell.ask_disconnect(&own, window, cx)))))
                .when(entry.is_some(), |menu| menu.item(item("Delete", Box::new(move |shell, window, cx| shell.delete_cluster(&cluster, window, cx)))))
                .when(web_link(&id, cx).is_some(), |menu| menu.item(item("Delete", Box::new(move |shell, window, cx| shell.delete_link(&link, window, cx)))))
                .item({
                    let id = id.clone();
                    item(if pinned { "Remove from Hotbar" } else { "Add to Hotbar" }, Box::new(move |shell, _, cx| shell.toggle_pin(&id, cx)))
                })
        }
    }

    fn move_pin(&self, from: usize, to: usize, cx: &mut Context<Self>) {
        store(cx).update(cx, |store, cx| {
            store.change(cx, |state| {
                if let Some(hotbar) = state.hotbars.iter_mut().find(|h| h.id == state.active_hotbar_id) {
                    hotbar.move_item(from, to);
                }
            });
        });
    }

    fn step_hotbar(&self, forward: bool, cx: &mut Context<Self>) {
        store(cx).update(cx, |store, cx| {
            store.change(cx, |state| {
                let count = state.hotbars.len().max(1);
                let at = state.hotbars.iter().position(|h| h.id == state.active_hotbar_id).unwrap_or_default();
                let next = (at + if forward { 1 } else { count - 1 }) % count;
                if let Some(hotbar) = state.hotbars.get(next) {
                    state.active_hotbar_id.clone_from(&hotbar.id);
                }
            });
        });
    }

    fn add_hotbar(&self, cx: &mut Context<Self>) {
        store(cx).update(cx, |store, cx| {
            store.change(cx, |state| {
                // The first number that is free, so the id is new after a removal too.
                let Some(n) = (1..).find(|n| !state.hotbars.iter().any(|h| h.id == format!("rens-{n}"))) else { return };
                let id = format!("rens-{n}");
                state.hotbars.push(Hotbar { id: id.clone(), name: format!("Hotbar {n}"), items: vec![None; HOTBAR_CELLS] });
                state.active_hotbar_id = id;
            });
        });
    }

    fn rename_hotbar(&self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(hotbar) = store(cx).read(cx).state.hotbars.iter().find(|h| h.id == id).cloned() else { return };
        let input = cx.new(|cx| InputState::new(window, cx).default_value(hotbar.name));
        input.update(cx, |input, cx| input.focus(window, cx));
        window.open_alert_dialog(cx, move |dialog, _, _| {
            let (field, id) = (input.clone(), hotbar.id.clone());
            dialog.title("Rename hotbar").width(px(360.)).child(Input::new(&input)).button_props(DialogButtonProps::default().ok_text("Rename").show_cancel(true)).on_ok(move |_, _, cx| {
                let name = field.read(cx).value().trim().to_owned();
                if name.is_empty() {
                    return false;
                }
                store(cx).update(cx, |store, cx| {
                    store.change(cx, |state| {
                        if let Some(hotbar) = state.hotbars.iter_mut().find(|h| h.id == id) {
                            hotbar.name = name;
                        }
                    });
                });
                true
            })
        });
    }

    fn remove_hotbar(&self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(hotbar) = store(cx).read(cx).state.hotbars.iter().find(|h| h.id == id).cloned() else { return };
        window.open_alert_dialog(cx, move |dialog, _, _| {
            let id = hotbar.id.clone();
            dialog
                .title(format!("Remove the hotbar {}?", hotbar.name))
                .description("The clusters stay in the catalog.")
                .button_props(DialogButtonProps::default().ok_text("Remove").ok_variant(ButtonVariant::Danger).show_cancel(true))
                .on_ok(move |_, _, cx| {
                    store(cx).update(cx, |store, cx| {
                        store.change(cx, |state| {
                            if state.hotbars.len() > 1 {
                                state.hotbars.retain(|h| h.id != id);
                                if state.active_hotbar_id == id {
                                    state.active_hotbar_id = state.hotbars.first().map(|h| h.id.clone()).unwrap_or_default();
                                }
                            }
                        });
                    });
                    true
                })
        });
    }

    fn render_hotbar_selector(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let state = &store(cx).read(cx).state;
        let at = state.hotbars.iter().position(|h| h.id == state.active_hotbar_id).unwrap_or_default();
        let (only, name) = (state.hotbars.len() < 2, state.hotbars.get(at).map(|h| h.name.clone()).unwrap_or_default());
        let this = cx.entity().downgrade();
        let menu = Button::new("hotbar-menu").ghost().compact().tooltip(name).label((at + 1).to_string()).dropdown_menu_with_anchor(Anchor::BottomLeft, move |menu, _, _| {
            let item = |title: &'static str, act: fn(&Self, &mut Window, &mut Context<Self>)| {
                let this = this.clone();
                PopupMenuItem::new(title).on_click(move |_, window, cx| _ = this.update(cx, |shell, cx| act(shell, window, cx)))
            };
            menu.item(item("Add hotbar", |shell, _, cx| shell.add_hotbar(cx)))
                .item(item("Rename hotbar", |shell, window, cx| shell.rename_hotbar(&active_hotbar(cx), window, cx)))
                .item(item("Remove hotbar", |shell, window, cx| shell.remove_hotbar(&active_hotbar(cx), window, cx)).disabled(only))
        });
        div()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .h(px(25.))
            .bg(p.layout_background)
            .text_size(px(12.))
            .child(ui::icon_button("previous-hotbar", "arrow_left", "Previous hotbar", ui::ICON, cx).on_click(cx.listener(|this, _, _, cx| this.step_hotbar(false, cx))).test_support())
            .child(menu)
            .child(ui::icon_button("next-hotbar", "arrow_right", "Next hotbar", ui::ICON, cx).on_click(cx.listener(|this, _, _, cx| this.step_hotbar(true, cx))).test_support())
    }

    /// Shows that the connection of the open cluster is lost.
    fn render_status_bar(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let p = pal(cx);
        let bar = div().id("status-bar").flex().flex_none().items_center().gap(px(8.)).h(px(21.)).px(px(8.)).text_size(px(12.)).bg(p.primary);
        let Page::Cluster(id) = &self.page else { return bar };
        let Some(pane) = self.clusters.get(id).cloned() else { return bar };
        let cluster = pane.read(cx);
        let Some(trouble) = cluster.trouble().filter(|_| !cluster.shows_trouble(cx)) else { return bar };
        let since = format::local_time(trouble.since);
        let since = since.get(11..19).unwrap_or(&since);
        let next = cluster.next_try().map_or_else(|| "Connecting ...".to_owned(), |seconds| format!("Next try in {seconds} s."));
        let name = display_name(&store(cx).read(cx).settings(id).preferences.cluster_name, &cluster.entry);
        let moved = trouble.moved;
        let text = if moved {
            format!("The kubeconfig has another address for {name}. The tabs here belong to the old one, and a new connection closes them.")
        } else {
            format!("No connection to {name} since {since}. The data on the screen can be old. {next}")
        };
        let button = cluster.next_try().is_some().then(|| {
            div().id("try-now").flex_none().px(px(6.)).rounded(px(3.)).bg(black().opacity(0.15)).cursor_pointer().child(if moved { "Connect to the new address" } else { "Try now" }).on_click(move |_, window, cx| {
                pane.update(cx, |pane, cx| if moved { pane.connect(window, cx) } else { pane.try_link(false, window, cx) });
            }).test_support()
        });
        let error = trouble.error.clone();
        bar.bg(p.color_warning)
            .text_color(black())
            .child(ui::material("warning", 14.))
            .child(div().flex_none().child(text))
            .children(button)
            .child(div().flex_1().min_w_0().truncate().opacity(0.75).child(error.clone()))
            .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(error.clone()).build(window, cx))
    }

    fn render_top_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let dim = p.text_color_dimmed;
        let newer = if let Update::Newer(version) = &store(cx).read(cx).update { Some(version.clone()) } else { None };
        let (can_back, can_forward) = (!self.back.is_empty(), !self.forward.is_empty());
        // The buttons of the window do not become smaller.
        let start = px(HOTBAR_WIDTH + 16.).max(gpui_kit::px(80.));
        // A press on a button must not become a move of the window, and two fast clicks must not maximize it.
        let group = || {
            div().flex().flex_none().items_center().gap(px(16.)).on_mouse_down(MouseButton::Left, |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
        };
        let left = group()
            .child(ui::icon_button("home", "home", "Catalog", ui::ICON, cx).on_click(cx.listener(|this, _, window, cx| this.go(Page::Catalog, window, cx))).test_support())
            .child(
                ui::icon_button("back", "arrow_back", "Back", ui::ICON, cx)
                    .when(!can_back, |el| el.text_color(dim))
                    .on_click(cx.listener(|this, _, window, cx| this.step(true, window, cx)))
                    .test_support(),
            )
            .child(
                ui::icon_button("forward", "arrow_forward", "Forward", ui::ICON, cx)
                    .when(!can_forward, |el| el.text_color(dim))
                    .on_click(cx.listener(|this, _, window, cx| this.step(false, window, cx)))
                    .test_support(),
            );
        let right = group()
            .children(newer.map(|version| {
                let page = rens_core::update::page(&version);
                div().id("update").flex_none().px(px(10.)).py(px(3.)).rounded(px(3.)).bg(p.primary).text_color(p.sidebar_active_color).text_size(px(12.)).cursor_pointer().role(Role::Link).child(format!("Rens {version} is available")).on_click(move |_, _, cx| cx.open_url(&page)).test_support()
            }))
            .child(ui::icon_button("terminals", "terminal", "Terminal", ui::ICON, cx).on_click(cx.listener(|this, _, window, cx| this.go(Page::Terminal, window, cx))).test_support())
            .child(ui::icon_button("preferences", "settings", "Preferences", ui::ICON, cx).on_click(cx.listener(|this, _, window, cx| this.go(Page::Preferences, window, cx))).test_support());
        let bar = div().flex().flex_1().min_w_0().h_full().items_center().gap(px(16.)).pr(px(16.)).child(left);
        if cfg!(target_os = "linux") {
            // It moves the window and adds the buttons of the window, unless the desktop draws a title bar.
            let bar = bar.child(div().flex_1()).child(right);
            return TitleBar::new().h(px(40.)).pl(start).border_b_0().bg(p.layout_background).text_color(p.text_color_primary).child(bar).into_any_element();
        }
        let space = div().flex_1().h_full().on_mouse_down(MouseButton::Left, |event, window, _| {
            if event.click_count == 2 { window.titlebar_double_click() } else { window.start_window_move() }
        });
        div().id("top-bar").flex().flex_none().h(px(40.)).pl(start).bg(p.layout_background).child(bar.child(space).child(right)).into_any_element()
    }

    fn render_hotbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let state = &store(cx).read(cx).state;
        let hotbar = state.hotbars.iter().find(|h| h.id == state.active_hotbar_id);
        let items = hotbar.map(|h| h.items.clone()).unwrap_or_else(|| vec![None; HOTBAR_CELLS]);
        let cells: Vec<_> = items.into_iter().enumerate().map(|(ix, item)| self.render_hotbar_cell(ix, item, cx)).collect();
        div()
            .flex()
            .flex_col()
            .flex_none()
            .w(px(HOTBAR_WIDTH))
            .h_full()
            .bg(p.main_background)
            .child(div().id("hotbar").flex_1().min_h_0().overflow_y_scroll().flex().flex_col().items_center().pt(px(4.)).children(cells))
            .child(self.render_hotbar_selector(cx))
    }

    fn render_hotbar_cell(&self, ix: usize, item: Option<HotbarItem>, cx: &mut Context<Self>) -> AnyElement {
        let p = pal(cx);
        let over = p.primary;
        let cell = div()
            .id(("cell", ix))
            .flex_none()
            .my(px(12.))
            .size(px(40.))
            .rounded(px(6.))
            .drag_over::<HotbarDrag>(move |s, _, _, _| s.border_2().border_color(over))
            .on_drop(cx.listener(move |this, from: &HotbarDrag, _, cx| this.move_pin(from.0, ix, cx)));
        let Some(item) = item else { return cell.bg(p.layout_background).into_any_element() };
        let uid = item.entity.uid;
        let store = store(cx).read(cx);
        let general = general(&uid);
        let is_cluster = store.entry(&uid).is_some();
        let is_known = is_cluster || general.is_some() || web_link(&uid, cx).is_some();
        let active = general.as_ref().map_or_else(|| Page::Cluster(uid.clone()), |(page, ..)| page.clone()) == self.page;
        let settings = store.settings(&uid).preferences;
        let name = if settings.cluster_name.is_empty() { item.entity.name } else { settings.cluster_name.clone() };
        let online = self.clusters.get(&uid).is_some_and(|c| c.read(cx).is_ready());
        let (accent, primary) = (p.text_color_accent, p.primary);
        let face = if let Some((_, _, icon)) = general {
            div().size_full().rounded(px(6.)).bg(primary).text_color(white()).flex().items_center().justify_center().child(ui::material(icon, ui::ICON))
        } else {
            ui::avatar(&name, &settings, 40.)
        };
        let tip = SharedString::from(name.clone());
        cell.relative()
            .cursor_pointer()
            .role(Role::Button)
            .aria_label(tip.clone())
            .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx))
            // The context of this item is not in a kubeconfig file now.
            .when(!is_known, |el| el.opacity(0.4))
            .on_drag(HotbarDrag(ix), move |_, _, _, cx| cx.new(|_| DragName(name.clone())))
            .child(face)
            .when(active, |el| el.child(div().absolute().inset(px(-5.)).rounded(px(9.)).border_3().border_color(accent)))
            .when(is_cluster, |el| {
                el.child(div().absolute().left(px(3.)).top(px(3.)).size(px(8.)).rounded_full().bg(if online { primary } else { black().opacity(0.4) }))
            })
            .on_click(cx.listener({
                let uid = uid.clone();
                move |this, _, window, cx| this.open_thing(&uid, window, cx)
            }))
            .test_support()
            .map(|el| div().flex_none().child(el).context_menu(self.thing_menu(&uid, cx)).into_any_element())
    }
}

/// `Instant` stops while the computer sleeps, and `SystemTime` does not.
fn slept(instant: Duration, system: Duration) -> bool {
    system > instant + Duration::from_secs(5)
}

fn active_hotbar(cx: &App) -> String {
    store(cx).read(cx).state.active_hotbar_id.clone()
}

/// Asks for kubeconfig files and folders. The catalog follows them from then on.
pub fn sync_files(window: &mut Window, cx: &mut App) {
    let options = PathPromptOptions { files: true, directories: true, multiple: true, prompt: Some("Sync".into()) };
    let answer = cx.prompt_for_paths(options);
    window
        .spawn(cx, async move |cx| {
            // Without the window nobody can read the message.
            _ = match answer.await {
                Ok(Ok(Some(paths))) => cx.update(|_, cx| store(cx).update(cx, |store, cx| store.change(cx, |state| state.preferences.sync(&paths)))),
                Ok(Err(error)) => cx.update(|window, cx| window.push_notification(Notification::error(error.to_string()), cx)),
                // The user cancelled the dialog.
                _ => return,
            };
        })
        .detach();
}

impl Render for Shell {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = match &self.page {
            Page::Cluster(id) => self.clusters.get(id).map(|c| c.clone().into_any_element()),
            Page::AddCluster | Page::Settings(_) | Page::Preferences | Page::Import => self.form.clone().map(IntoElement::into_any_element),
            Page::Terminal => self.terminals.clone().map(IntoElement::into_any_element),
            Page::Welcome => Some(self.render_welcome(cx).into_any_element()),
            Page::Catalog => None,
        };
        let content = content.unwrap_or_else(|| self.render_catalog(cx).into_any_element());
        let p = pal(cx);
        let hides = store(cx).read(cx).state.preferences.hotbar_auto_hide;
        let watch = cx.listener(|this: &mut Self, over: &bool, _, cx| {
            this.hotbar_shown = *over;
            cx.notify();
        });
        let hotbar = if !hides {
            self.render_hotbar(cx).into_any_element()
        } else if self.hotbar_shown {
            // It lies over the page, so the page does not move.
            div().w_0().h_full().child(deferred(div().id("hidden-hotbar").absolute().left_0().top_0().bottom_0().occlude().on_hover(watch).child(self.render_hotbar(cx)))).into_any_element()
        } else {
            div().id("hotbar-edge").absolute().left_0().top_0().bottom_0().w(px(8.)).occlude().on_hover(watch).into_any_element()
        };
        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(p.main_background)
            .text_color(p.text_color_primary)
            .text_size(px(14.))
            .child(self.render_top_bar(cx))
            .child(div().flex().flex_1().min_h_0().child(hotbar).child(div().flex_1().min_w_0().h_full().child(content)))
            .child(self.render_status_bar(cx))
            .children(self.palette.as_ref().map(|(list, hint, _)| commands::render(list, hint, cx)))
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;
    #[cfg(target_os = "linux")]
    use gpui_kit::{Decorations, Tiling};
    use gpui_kit::{AppContext, Entity, TestAppContext, WindowHandle, base::Root, test::TestWindowExt};
    use super::{ClusterForm, OpenSettings, Page, Shell, Update};

    /// The window of the app with an empty profile in the folder.
    fn open(profile: &std::path::Path, cx: &mut TestAppContext) -> (Entity<Shell>, WindowHandle<Root>) {
        cx.update(crate::commands::init);
        crate::store::test_window(profile, cx, Shell::new)
    }

    #[gpui_kit::test]
    fn about_names_the_author_and_the_repository(cx: &mut TestAppContext) {
        let profile = tempfile::tempdir().unwrap();
        let (_shell, window) = open(profile.path(), cx);
        // With a known version the dialog does not ask GitHub.
        cx.update(|cx| crate::store::store(cx).update(cx, |store, _| store.update = Update::Newer("9.8.7".into())));
        cx.update(|cx| cx.dispatch_action(&crate::commands::About));
        cx.run_until_parked();
        for (title, url) in [("Author", "https://github.com/rvvg"), ("Repository", "https://github.com/rvvg/rens"), ("new-version", "https://github.com/rvvg/rens/releases/tag/v9.8.7")] {
            cx.update_window(window.into(), |_, window, cx| {
                window.render_frame(cx);
                window.click(title, cx);
            }).unwrap();
            assert_eq!(cx.opened_url().as_deref(), Some(url));
        }
    }

    #[cfg(target_os = "linux")]
    #[gpui_kit::test]
    fn the_top_bar_has_the_buttons_of_the_window(cx: &mut TestAppContext) {
        let profile = tempfile::tempdir().unwrap();
        let (_shell, window) = open(profile.path(), cx);
        // The desktop draws its own title bar with these buttons.
        cx.simulate_window_decorations_change(window.into(), Decorations::Server);
        cx.run_until_parked();
        cx.update_window(window.into(), |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("close").is_none());
        }).unwrap();
        cx.simulate_window_decorations_change(window.into(), Decorations::Client { tiling: Tiling::default() });
        cx.run_until_parked();
        cx.update_window(window.into(), |_, window, cx| {
            window.render_frame(cx);
            for button in ["minimize", "maximize", "close", "preferences"] {
                assert!(window.find(button).visible(), "{button} is not on the screen");
            }
            // A test window cannot become larger: it stops the test when it is asked to.
            window.double_click("home", cx);
            window.click("close", cx);
        }).unwrap();
        cx.run_until_parked();
        assert!(cx.windows().is_empty());
    }

    #[gpui_kit::test]
    fn a_new_version_opens_its_page(cx: &mut TestAppContext) {
        let profile = tempfile::tempdir().unwrap();
        let (_shell, window) = open(profile.path(), cx);
        cx.update_window(window.into(), |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("update").is_none());
            crate::store::store(cx).update(cx, |store, cx| {
                store.update = Update::Newer("9.8.7".into());
                cx.notify();
            });
        }).unwrap();
        cx.run_until_parked();
        cx.update_window(window.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click("update", cx);
        }).unwrap();
        assert_eq!(cx.opened_url().as_deref(), Some("https://github.com/rvvg/rens/releases/tag/v9.8.7"));
    }

    #[gpui_kit::test]
    fn the_catalog_says_that_the_login_shell_failed(cx: &mut TestAppContext) {
        let profile = tempfile::tempdir().unwrap();
        let (_shell, window) = open(profile.path(), cx);
        cx.update_window(window.into(), |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("note-0").is_none());
            crate::store::store(cx).update(cx, |store, cx| {
                store.shell_note = Some("zsh did not finish".into());
                store.notes = vec!["a kubeconfig is damaged".into()];
                cx.notify();
            });
        }).unwrap();
        cx.run_until_parked();
        cx.update_window(window.into(), |_, window, cx| {
            window.render_frame(cx);
            assert!(window.find("note-0").visible() && window.find("note-1").visible());
        }).unwrap();
    }

    #[gpui_kit::test]
    fn catalog_preferences_and_history(cx: &mut TestAppContext) {
        let profile = tempfile::tempdir().unwrap();
        let (shell, window) = open(profile.path(), cx);
        cx.update_window(window.into(), |_, window, cx| {
            window.render_frame(cx);
            assert!(shell.read(cx).page == Page::Catalog);
            for (button, page) in [("preferences", Page::Preferences), ("back", Page::Catalog), ("forward", Page::Preferences), ("home", Page::Catalog)] {
                assert!(window.find(button).visible());
                window.click(button, cx);
                assert!(shell.read(cx).page == page, "navigation failed after clicking {button}");
            }
        }).unwrap();
    }

    #[gpui_kit::test]
    fn the_first_start_asks_what_to_import(cx: &mut TestAppContext) {
        let profile = tempfile::tempdir().unwrap();
        cx.update(crate::commands::init);
        let (shell, window) = crate::store::test_window(profile.path(), cx, |window, cx| {
            crate::store::store(cx).update(cx, |store, _| store.state.first_start = true);
            Shell::new(window, cx)
        });
        cx.update_window(window.into(), |_, window, cx| {
            window.render_frame(cx);
            assert!(shell.read(cx).page == Page::Import);
            window.click("start-empty", cx);
        }).unwrap();
        cx.run_until_parked();
        cx.update(|cx| {
            let state = &crate::store::store(cx).read(cx).state;
            assert!(shell.read(cx).page == Page::Catalog && !state.first_start && state.preferences.paths().is_empty());
        });
    }

    #[gpui_kit::test]
    fn a_new_window_opens_the_last_page(cx: &mut TestAppContext) {
        let profile = tempfile::tempdir().unwrap();
        let text = "clusters: [{name: c, cluster: {server: 'https://127.0.0.1:1'}}]\ncontexts: [{name: one, context: {cluster: c, user: u}}]\n";
        let entries = rens_core::kubeconfig::add_pasted(text, &profile.path().join("kubeconfigs")).unwrap();
        let (shell, window) = open(profile.path(), cx);
        let store = cx.update(|cx| crate::store::store(cx));
        let page_after = |page: Page, cx: &mut TestAppContext| {
            cx.update(|cx| store.update(cx, |store, _| store.state.last_page = page.kept().unwrap()));
            let mut shell = None;
            _ = cx.open_window(gpui_kit::size(gpui_kit::px(1440.), gpui_kit::px(900.)), |window, cx| {
                let view = cx.new(|cx| Shell::new(window, cx));
                shell = Some(view.clone());
                Root::new(view, window, cx)
            });
            cx.run_until_parked();
            shell.unwrap()
        };
        cx.update_window(window.into(), |_, window, cx| shell.update(cx, |shell, cx| shell.go(Page::Preferences, window, cx))).unwrap();
        cx.update(|cx| assert_eq!(store.read(cx).state.last_page.name, "preferences"));
        cx.simulate_window_resize(window.into(), gpui_kit::size(gpui_kit::px(900.), gpui_kit::px(700.)));
        cx.run_until_parked();
        cx.update(|cx| assert_eq!(store.read(cx).state.window.as_ref().map(|w| (w.width, w.height)), Some((900., 700.))));
        let shell = page_after(Page::Welcome, cx);
        cx.update(|cx| assert!(shell.read(cx).page == Page::Welcome && shell.read(cx).back.len() == 1));
        // The kubeconfigs are still on their way.
        cx.update(|cx| store.update(cx, |store, _| store.is_read = false));
        let settings = Page::Settings(entries[0].id.clone());
        let shell = page_after(settings.clone(), cx);
        cx.update(|cx| {
            assert!(shell.read(cx).page == Page::Catalog);
            store.update(cx, |store, cx| store.add_clusters(entries.clone(), cx));
        });
        cx.run_until_parked();
        cx.update(|cx| assert!(shell.read(cx).page == settings));
        // A cluster that is gone does not open later.
        cx.update(|cx| store.update(cx, |store, cx| {
            store.is_read = true;
            store.remove_cluster(&entries[0], cx);
        }));
        let shell = page_after(settings, cx);
        cx.update(|cx| store.update(cx, |store, cx| store.add_clusters(entries.clone(), cx)));
        cx.run_until_parked();
        cx.update(|cx| assert!(shell.read(cx).page == Page::Catalog));
    }

    #[gpui_kit::test]
    fn the_settings_open_at_the_part_that_the_user_needs(cx: &mut TestAppContext) {
        let profile = tempfile::tempdir().unwrap();
        let (shell, window) = open(profile.path(), cx);
        let text = "clusters: [{name: c, cluster: {server: 'https://127.0.0.1:1'}}]\ncontexts: [{name: one, context: {cluster: c, user: u}}]\n";
        let folder = cx.update(|cx| crate::store::store(cx).read(cx).kubeconfig_folder());
        let entries = rens_core::kubeconfig::add_pasted(text, &folder).unwrap();
        let id = entries[0].id.clone();
        cx.update(|cx| crate::store::store(cx).update(cx, |store, cx| store.add_clusters(entries, cx)));
        let mut top = |place: Option<OpenSettings>| {
            cx.update_window(window.into(), |_, window, cx| shell.update(cx, |shell, cx| {
                shell.go(Page::Catalog, window, cx);
                shell.go(Page::Settings(id.clone()), window, cx);
            })).unwrap();
            let form = cx.update(|cx| shell.read(cx).form.clone().unwrap().downcast::<ClusterForm>().ok().unwrap());
            if let Some(place) = place {
                cx.update(|cx| form.read(cx).show(place));
            }
            // The first frame must already be at the right place.
            cx.update_window(window.into(), |_, window, cx| window.render_frame(cx)).unwrap();
            cx.update(|cx| form.read(cx).top())
        };
        let (start, namespaces, metrics) = (top(None), top(Some(OpenSettings::Namespaces)), top(Some(OpenSettings::Metrics)));
        assert!(start == gpui_kit::px(0.) && namespaces < start && metrics < namespaces, "{start:?} {namespaces:?} {metrics:?}");
    }

    #[gpui_kit::test]
    fn a_cluster_is_deleted_from_the_catalog(cx: &mut TestAppContext) {
        let profile = tempfile::tempdir().unwrap();
        let (shell, window) = open(profile.path(), cx);
        let text = "clusters: [{name: c, cluster: {server: 'https://127.0.0.1:1'}}]\ncontexts: [{name: one, context: {cluster: c, user: u}}, {name: two, context: {cluster: c, user: u}}]\n";
        let folder = cx.update(|cx| crate::store::store(cx).read(cx).kubeconfig_folder());
        let entries = rens_core::kubeconfig::add_pasted(text, &folder).unwrap();
        let file = entries[0].path.clone();
        cx.update(|cx| crate::store::store(cx).update(cx, |store, cx| store.add_clusters(entries.clone(), cx)));
        let mut delete = |id: &str, answer: &'static str| {
            cx.update_window(window.into(), |_, window, cx| {
                window.render_frame(cx);
                shell.update(cx, |shell, cx| shell.delete_cluster(id, window, cx));
                window.render_frame(cx);
            }).unwrap();
            // A dialog takes no answer before its first frame is done.
            cx.run_until_parked();
            cx.update_window(window.into(), |_, window, cx| {
                window.render_frame(cx);
                window.click(answer, cx);
            }).unwrap();
            cx.run_until_parked();
            cx.update(|cx| crate::store::store(cx).read(cx).entries.iter().map(|e| e.context.clone()).collect::<Vec<_>>())
        };
        assert_eq!(delete(&entries[0].id, "cancel"), ["one", "two"]);
        assert_eq!(delete(&entries[0].id, "ok"), ["two"]);
        assert!(file.exists());
        assert!(delete(&entries[1].id, "ok").is_empty());
        assert!(!file.exists());
        // The same text brings both back.
        let entries = rens_core::kubeconfig::add_pasted(text, &folder).unwrap();
        cx.update(|cx| {
            crate::store::store(cx).update(cx, |store, cx| {
                store.add_clusters(entries, cx);
                assert_eq!((store.entries.len(), store.state.removed_clusters.len()), (2, 0));
                let first = store.entries[0].clone();
                store.remove_cluster(&first, cx);
                assert_eq!((store.entries.len(), store.state.removed_clusters.len()), (1, 1));
                store.restore_cluster(&first.id, cx);
                assert_eq!((store.entries.len(), store.state.removed_clusters.len()), (2, 0));
            });
        });
    }

    #[gpui_kit::test]
    fn a_click_beside_the_details_closes_them(cx: &mut TestAppContext) {
        let profile = tempfile::tempdir().unwrap();
        let (shell, window) = open(profile.path(), cx);
        let mut click = |at: &'static str| {
            cx.update_window(window.into(), |_, window, cx| {
                shell.update(cx, |shell, cx| {
                    shell.page = Page::Catalog;
                    shell.show_details(Some("catalog-entity".into()), cx);
                });
                window.render_frame(cx);
                assert!(window.try_find("close-drawer").is_some());
                window.click(at, cx);
                window.render_frame(cx);
                window.try_find("close-drawer").is_some()
            })
            .unwrap()
        };
        assert!(click("copy-name/General: Catalog"));
        assert!(!click("Name"));
    }

    #[test]
    fn a_sleep_is_seen() {
        let seconds = Duration::from_secs_f32;
        assert!(!super::slept(seconds(1.), seconds(1.1)));
        // A busy computer is late with both clocks.
        assert!(!super::slept(seconds(40.), seconds(40.)));
        // The user set the clock back.
        assert!(!super::slept(seconds(1.), seconds(0.)));
        assert!(super::slept(seconds(1.), seconds(600.)));
    }
}
