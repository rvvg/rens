//! The screen of one cluster: the connection, the sidebar and the open list.

mod create;
mod favorites;
mod link;
mod lists;
mod namespaces;
mod releases;
mod sidebar;

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use futures::StreamExt;
use futures::channel::mpsc;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::menu::PopupMenu;
use gpui_kit::component::popover::Popover;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::notification::Notification;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::prelude::*;
use gpui_kit::*;
use rens_core::actions::{Target, ask, run};
use rens_core::cluster::{ApiResource, Cluster, connect};
use rens_core::helm::{Chart, RELEASES as RELEASE_LABELS, Release, latest};
use rens_core::kinds::{Kind, Menu, group_of};
use rens_core::kubeconfig::Entry;
use rens_core::model::{Cell, ObjectRef, Row};
use rens_core::overview::{ClaimPods, ClaimUsage, Pod, PodWarnings, Requests, WORKLOADS as WORKLOAD_KINDS, Warning, claim_pods, claim_usage, fill_node, fill_pod, fill_volume, fill_warning, pod_warnings, requests};
use rens_core::prometheus::{Answer, Prometheus, Range, Scope};
use rens_core::shared::Gather;
use rens_core::state::{ClusterSettings, Favorite};
use rens_core::usage::{self, Usages};
use rens_core::watch::{Items, Kept, Query, Update};

use crate::act;
use crate::charts::{self, ChartDrawer};
use crate::commands::{Command, OpenPalette, short_name};
use crate::denied::Denied;
use crate::dock::{Dock, Link, ShowRelease};
use crate::drawer::Drawer;
use crate::forwards;
use crate::helm::{self, ReleaseDrawer};
use crate::icons::Icons;
use crate::list::{Layout, ListEvent, ListView, now};
use crate::overview::{ClusterOverview, OpenSettings, WorkloadsOverview};
use crate::repositories;
use crate::store::store;
use crate::theme::pal;
use link::Health;
pub use namespaces::NamespaceFilter;
use namespaces::NamespacesChanged;
use sidebar::{Child, DragName, GROUPS, Gate, gate, own_pages};
use crate::ui::{self, px};

const SIDEBAR_WIDTH: f32 = 200.;
const FAVORITES: &str = "sidebar-item-favorites";
/// Seconds between two checks of the kinds and of the permissions.
const REFRESH: u64 = 15 * 60;
const DRAWER_WIDTH: f32 = 725.;
/// The page of the port-forwards. The API has no such kind.
const FORWARDS: &str = "port-forwards";
const FORWARDS_TITLE: &str = "Port Forwarding";
const CLUSTER: &str = "cluster-overview";
const WORKLOADS: &str = "workloads-overview";
const RELEASES: &str = "helm-releases";
const CHARTS: &str = "helm-charts";

/// What the rows of a list are.
#[derive(Clone)]
enum Rows {
    Kind(ApiResource),
    Forwards,
    Releases,
    Charts,
}

/// The open panel at the right side.
struct Panel {
    view: AnyView,
    /// The view, when it shows an object.
    object: Option<Entity<Drawer>>,
    release: Option<Entity<ReleaseDrawer>>,
    _events: Subscription,
}

impl Panel {
    fn is_changed(&self, cx: &App) -> bool {
        self.object.as_ref().is_some_and(|d| d.read(cx).is_changed(cx)) || self.release.as_ref().is_some_and(|d| d.read(cx).is_changed(cx))
    }
}

/// A page that is not a list.
enum Overview {
    Cluster(Entity<ClusterOverview>),
    Workloads(Entity<WorkloadsOverview>),
}

enum Status {
    Connecting,
    Failed { is_login: bool, error: SharedString },
    Ready(Arc<Cluster>),
}

pub struct ClusterPane {
    pub entry: Entry,
    status: Status,
    log: Vec<SharedString>,
    /// `group/Kind` of the open list.
    page: String,
    list: Option<Entity<ListView>>,
    /// The kind of `list`.
    open: Option<Arc<Kind>>,
    /// Where the open page looks for its objects. See `place`.
    place: Vec<Place>,
    /// The page cannot open before Rens knows more about the role of the user.
    waits: bool,
    /// Shown in place of a page that the role of the user does not allow.
    denied: Option<Entity<Denied>>,
    /// The errors of such pages, by the kind and the namespace that Rens asked for. They live as long as what Rens knows about the role.
    refusals: HashMap<(String, Option<String>), SharedString>,
    _refusal: Task<()>,
    /// The table and the namespaces of `list`, when its rows are worth to keep.
    keeps: Option<(String, Vec<String>)>,
    kept: Kept,
    /// The columns of the custom resources that were open.
    customs: HashMap<String, Arc<Kind>>,
    /// Shown in place of the list.
    overview: Option<Overview>,
    source: Option<Arc<Prometheus>>,
    /// When the pane was on the screen the last time.
    seen: Instant,
    health: Health,
    /// The settings of the last check of the permissions.
    checked: (Vec<String>, bool),
    _link: Task<()>,
    /// The tabs under the list, while the cluster is connected.
    dock: Option<Entity<Dock>>,
    /// The open menu of a row and its place.
    menu: Option<(Entity<PopupMenu>, Point<Pixels>, Subscription)>,
    drawer: Option<Panel>,
    /// The rows of the open list of releases or of charts, by the uid of their row.
    releases: BTreeMap<Arc<str>, Arc<Release>>,
    charts: BTreeMap<Arc<str>, Chart>,
    /// The release that opens when it is in the list.
    wanted: Option<String>,
    drawer_width: f32,
    namespaces: Entity<NamespaceFilter>,
    /// The names of all namespaces. The filter has only those that the page can show.
    names: Vec<String>,
    expanded: BTreeMap<String, bool>,
    sidebar_width: f32,
    _check: Task<()>,
    /// `_check` runs.
    checks: bool,
    /// When the page started, and how long it goes on before it can start again with more namespaces.
    pace: (Instant, Duration),
    _connect: Task<()>,
    _refresh: Task<()>,
    _names: Task<()>,
    _preload: Task<()>,
    _watch: Task<()>,
    /// Fills the cells of the list that come from other objects.
    _extra: Vec<Task<()>>,
    _subscriptions: Vec<Subscription>,
    _list_events: Vec<Subscription>,
    _dock: Option<[Subscription; 2]>,
    _menu: Task<()>,
}

struct ResizeSidebar;

struct ResizeDrawer;

/// The namespaces of a list. An empty list means the whole cluster, and `None` means nowhere.
type Place = Option<Vec<String>>;

fn key(group: &str, kind: &str) -> String {
    format!("{group}/{kind}")
}

/// The page of the cluster that the user leaves for another page of the same cluster.
pub struct PageLeft(pub String);

impl EventEmitter<PageLeft> for ClusterPane {}
impl EventEmitter<OpenSettings> for ClusterPane {}

impl ClusterPane {
    pub fn new(entry: Entry, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let view = store(cx).read(cx).view(&entry.id);
        let namespaces = cx.new(|cx| NamespaceFilter::new(view.namespaces, window, cx));
        let changed = cx.subscribe_in(&namespaces, window, |this, filter, _: &NamespacesChanged, window, cx| {
            let selected = filter.read(cx).selected.clone();
            store(cx).update(cx, |store, cx| store.change_view(&this.entry.id, cx, |view| view.namespaces = selected));
            this.reopen(window, cx);
        });
        let mut this = Self {
            entry,
            status: Status::Connecting,
            log: Vec::new(),
            page: if view.last_page.is_empty() { CLUSTER.into() } else { view.last_page },
            list: None,
            open: None,
            place: Vec::new(),
            waits: false,
            denied: None,
            refusals: HashMap::new(),
            _refusal: Task::ready(()),
            keeps: None,
            kept: Kept::default(),
            customs: HashMap::new(),
            overview: None,
            source: None,
            seen: Instant::now(),
            health: Health::default(),
            checked: Default::default(),
            _link: Task::ready(()),
            dock: None,
            menu: None,
            drawer: None,
            releases: BTreeMap::new(),
            charts: BTreeMap::new(),
            wanted: None,
            drawer_width: DRAWER_WIDTH,
            namespaces,
            names: Vec::new(),
            _check: Task::ready(()),
            checks: false,
            pace: (Instant::now(), link::PACE),
            expanded: view.expanded,
            sidebar_width: if view.sidebar_width < 100. { SIDEBAR_WIDTH } else { view.sidebar_width.min(600.) },
            _connect: Task::ready(()),
            _refresh: Task::ready(()),
            _names: Task::ready(()),
            _preload: Task::ready(()),
            _watch: Task::ready(()),
            _extra: Vec::new(),
            _subscriptions: vec![changed],
            _list_events: Vec::new(),
            _dock: None,
            _menu: Task::ready(()),
        };
        this.connect(window, cx);
        this
    }

    pub fn is_ready(&self) -> bool {
        matches!(self.status, Status::Ready(_))
    }

    /// Loads the page again, or connects again after a failure.
    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Status::Ready(cluster) = &self.status else { return self.connect(window, cx) };
        if self.trouble().is_some_and(|t| t.hides_page) {
            return self.try_link(false, window, cx);
        }
        // The user does not trust the rows on the screen, so their watchers must not go on.
        cluster.watches.forget();
        // Perhaps the user has a new role.
        if self.denied.is_some() || self.list.as_ref().is_some_and(|list| list.read(cx).denied().is_some()) {
            return self.refresh(true, window, cx);
        }
        self.reopen(window, cx);
    }

    pub fn open_shell(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(dock) = &self.dock {
            dock.update(cx, |dock, cx| dock.open_shell(window, cx));
        }
    }

    /// The version and the distribution of the open cluster.
    pub fn about(&self) -> Option<(String, &'static str)> {
        let Status::Ready(cluster) = &self.status else { return None };
        Some((cluster.version.clone(), rens_core::cluster::distribution(&cluster.version, &self.entry.server)))
    }

    fn reopen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_page(self.page.clone(), window, cx);
    }

    pub fn page(&self) -> &str {
        &self.page
    }

    /// Opens a page because the user asks for it, so `Back` can return to the page before it.
    pub fn navigate(&mut self, page: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.page == page {
            return self.open_page(page, window, cx);
        }
        self.leave_drawer(window, cx, move |this, window, cx| {
            cx.emit(PageLeft(this.page.clone()));
            this.open_page(page.clone(), window, cx);
        });
    }

    /// Does what closes the panel or puts another one in its place. Text of the user in it needs a question first.
    pub(crate) fn leave_drawer(&mut self, window: &mut Window, cx: &mut Context<Self>, then: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static) {
        if !self.drawer.as_ref().is_some_and(|d| d.is_changed(cx)) {
            return then(self, window, cx);
        }
        let this = cx.entity().downgrade();
        ui::ask_discard("The panel with the details has text that is not saved.".into(), window, cx, move |window, cx| {
            // The cluster can be disconnected while the dialog is open.
            _ = this.update(cx, |this, cx| {
                this.drawer = None;
                then(this, window, cx);
            });
        });
    }

    /// What the user would lose without this cluster.
    pub fn unsaved(&self, cx: &App) -> Vec<String> {
        let mut out = self.dock.as_ref().map(|dock| dock.read(cx).unsaved(cx)).unwrap_or_default();
        if self.drawer.as_ref().is_some_and(|d| d.is_changed(cx)) {
            out.push("the panel with the details".into());
        }
        out
    }

    /// The ages on the screen run also when the cluster sends no change.
    pub fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.seen = Instant::now();
        self.check_settings(window, cx);
        // The user changed how the cluster finds its metrics. A panel with text of the user can finish first.
        if !self.drawer.as_ref().is_some_and(|d| d.is_changed(cx))
            && self.source.as_ref().is_some_and(|s| !s.is_for(&store(cx).read(cx).settings(&self.entry.id).preferences)) {
            self.source = None;
            self.close_drawer(cx);
            self.open_page(self.page.clone(), window, cx);
        }
        match &self.overview {
            Some(Overview::Cluster(page)) => page.update(cx, |page, cx| page.tick(cx)),
            Some(Overview::Workloads(page)) => page.update(cx, |page, cx| page.tick(cx)),
            None => {}
        }
        if let Some(list) = &self.list {
            list.update(cx, |_, cx| cx.notify());
        }
        match &self.drawer {
            Some(Panel { object: Some(drawer), .. }) => drawer.update(cx, |drawer, cx| drawer.tick(cx)),
            Some(panel) => App::notify(cx, panel.view.entity_id()),
            None => {}
        }
    }

    /// Opens an overview, or the list of a built-in or a custom kind.
    pub fn open_page(&mut self, page: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.page != page && self.drawer.as_ref().is_some_and(|d| d.is_changed(cx)) {
            return self.leave_drawer(window, cx, move |this, window, cx| this.open_page(page.clone(), window, cx));
        }
        let Status::Ready(cluster) = &self.status else { return };
        let cluster = cluster.clone();
        let (group, name) = page.split_once('/').unwrap_or(("", &page));
        let first = cluster.kinds.iter().map(|k| &k.api).chain(cluster.custom.iter().map(|c| &c.api)).next().map(|api| key(&api.group, &api.kind));
        let gate = gate(&cluster, &page);
        // Nobody chose this page. A user who may not see the nodes starts with another one.
        let is_start = page == CLUSTER && store(cx).read(cx).view(&self.entry.id).last_page.is_empty();
        if is_start && !matches!(gate, Gate::Open | Gate::Wait) {
            match (sidebar::gate(&cluster, WORKLOADS), &first) {
                (Gate::Open, _) => return self.open_page(WORKLOADS.into(), window, cx),
                (_, Some(first)) if cluster.checking().is_none() => return self.open_page(first.clone(), window, cx),
                _ => {}
            }
        }
        if let Gate::Refused(api) = &gate {
            self.close_list(cx);
            self.waits = is_start && cluster.checking().is_some();
            self.denied = (!self.waits).then(|| self.refusal(&cluster, api, cx));
        } else if gate == Gate::Wait && page != FORWARDS {
            // The role can still turn out to allow it.
            self.close_list(cx);
            self.waits = true;
        } else if page == favorites::PAGE {
            self.close_list(cx);
        } else if page == FORWARDS {
            self.open_forwards(window, cx);
        } else if page == RELEASES && gate == Gate::Open {
            self.open_releases(&cluster, window, cx);
        } else if page == CHARTS {
            self.open_charts(window, cx);
        } else if page == WORKLOADS && gate == Gate::Open {
            self.open_workloads(cluster, window, cx);
        } else if page == CLUSTER && gate == Gate::Open {
            self.open_cluster(cluster, window, cx);
        } else if let Some(kind) = cluster.kind(group, name).cloned() {
            self.open_kind(&cluster, kind, window, cx);
        } else if let Some(kind) = self.customs.get(&page).cloned() {
            self.open_kind(&cluster, kind, window, cx);
        } else if let Some(custom) = cluster.custom.iter().find(|c| c.api.group == group && c.api.kind == name).cloned() {
            // The list of the page before must not start again while the columns are on their way.
            self.close_list(cx);
            self.log = vec!["Loading ...".into()];
            self._watch = cx.spawn_in(window, async move |this, cx| {
                let kind = ask(async move { cluster.custom_kind(&custom).await }).await;
                _ = this.update_in(cx, |this, window, cx| match kind {
                    Ok(kind) => {
                        let kind = Arc::new(kind);
                        this.customs.insert(this.page.clone(), kind.clone());
                        // The rights can be newer now.
                        let Status::Ready(cluster) = &this.status else { return };
                        this.open_kind(&cluster.clone(), kind, window, cx);
                    }
                    Err(error) => {
                        this.close_list(cx);
                        this.log = vec![error.to_string().into()];
                        cx.notify();
                    }
                });
            });
        } else if let Some(first) = first {
            // The saved page is of a kind that this cluster does not have now.
            return self.open_page(first, window, cx);
        } else if page != CLUSTER {
            return self.open_page(CLUSTER.into(), window, cx);
        } else {
            self.close_list(cx);
        }
        if self.page != page {
            self.drawer = None;
            store(cx).update(cx, |store, cx| store.change_view(&self.entry.id, cx, |view| view.last_page.clone_from(&page)));
            self.page = page;
        }
        self.place = self.place(cx);
        self.pace = (Instant::now(), link::PACE);
        self.show_names(cx);
        self.check_rights(window, cx);
        cx.notify();
    }

    fn open_cluster(&mut self, cluster: Arc<Cluster>, window: &mut Window, cx: &mut Context<Self>) {
        self.close_list(cx);
        let source = self.source(&cluster, cx);
        let entry = self.entry.clone();
        let page = cx.new(|cx| ClusterOverview::new(cluster, entry, source, window, cx));
        self._list_events = vec![
            cx.subscribe_in(&page, window, |this, _, event: &ListEvent, window, cx| this.on_link(event, window, cx)),
            cx.subscribe(&page, |_, _, _: &OpenSettings, cx| cx.emit(OpenSettings::Top)),
        ];
        self.overview = Some(Overview::Cluster(page));
    }

    fn open_workloads(&mut self, cluster: Arc<Cluster>, window: &mut Window, cx: &mut Context<Self>) {
        self.close_list(cx);
        let (namespaces, chosen) = (self.selected(&cluster, cx), self.namespaces.read(cx).selected.len());
        let filter = self.namespaces.clone();
        let page = cx.new(|cx| WorkloadsOverview::new(cluster, filter, &namespaces, chosen, window, cx));
        self._list_events = vec![cx.subscribe_in(&page, window, |this, _, event: &ListEvent, window, cx| this.on_link(event, window, cx))];
        self.overview = Some(Overview::Workloads(page));
    }

    /// Opens the details of an object, or the list of a kind when the target has no name.
    fn follow(&mut self, target: &ObjectRef, window: &mut Window, cx: &mut Context<Self>) {
        let Status::Ready(cluster) = &self.status else { return };
        let group = group_of(&target.api_version);
        if target.name.is_empty() {
            return self.navigate(key(group, &target.kind), window, cx);
        }
        let (Some(api), Some(dock)) = (cluster.api(&target.api_version, &target.kind).cloned(), self.dock.clone()) else {
            return window.push_notification(Notification::error(format!("You may not list {} in this cluster, or it does not have this kind.", target.kind)), cx);
        };
        if self.drawer.as_ref().is_some_and(|d| d.is_changed(cx)) {
            let target = target.clone();
            return self.leave_drawer(window, cx, move |this, window, cx| this.follow(&target, window, cx));
        }
        let cluster = cluster.clone();
        let source = self.source(&cluster, cx);
        let drawer = cx.new(|cx| Drawer::new(dock, (cluster, source), target.clone(), api, window, cx));
        self.show_panel(&drawer, window, cx);
        if let Some(panel) = &mut self.drawer {
            panel.object = Some(drawer);
        }
    }

    fn show_panel<V: Render + EventEmitter<ListEvent>>(&mut self, view: &Entity<V>, window: &mut Window, cx: &mut Context<Self>) {
        let _events = cx.subscribe_in(view, window, |this, _, event, window, cx| match event {
            ListEvent::Close => this.ask_close_drawer(window, cx),
            _ => this.on_link(event, window, cx),
        });
        self.drawer = Some(Panel { view: view.clone().into(), object: None, release: None, _events });
        cx.notify();
    }

    pub fn ask_close_drawer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.leave_drawer(window, cx, |this, _, cx| this.close_drawer(cx));
    }

    /// A click beside the panel closes it. A click that opened another panel or a dialog did its work already.
    fn click_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(before) = self.drawer.as_ref().map(|d| d.view.entity_id()) else { return };
        // All events of the click come first. An overview passes some of them on, so `defer_in` would be too early.
        cx.spawn_in(window, async move |this, cx| {
            // Without the window there is no panel.
            _ = this.update_in(cx, |this, window, cx| {
                if this.drawer.as_ref().is_some_and(|d| d.view.entity_id() == before) && !window.has_active_dialog(cx) {
                    this.ask_close_drawer(window, cx);
                }
            });
        })
        .detach();
    }

    fn close_drawer(&mut self, cx: &mut Context<Self>) {
        self.drawer = None;
        if let Some(list) = &self.list {
            list.update(cx, |list, cx| list.set_open(None, cx));
        }
        cx.notify();
    }

    /// Rens does not know yet whether the role of the user allows the page.
    fn render_wait(cluster: &Cluster, cx: &App) -> impl IntoElement + use<> {
        let checked = cluster.checking().map(|(checked, all)| format!("{checked} of {all} namespaces are checked."));
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(8.))
            .text_color(pal(cx).text_color_secondary)
            .child("Rens checks what your role allows...")
            .children(checked)
    }

    /// Why the user may not list the kind, with the error of the cluster. Rens asks for this error once until it checks the role again.
    fn refusal(&mut self, cluster: &Arc<Cluster>, api: &ApiResource, cx: &mut Context<Self>) -> Entity<Denied> {
        let namespace = self.selected(cluster, cx).into_iter().next();
        let place = (key(&api.group, &api.kind), namespace.clone());
        let known = self.refusals.get(&place).cloned();
        let is_known = known.is_some();
        let denied = cx.new(|_| Denied::new(known));
        if !is_known {
            let (cluster, api, view) = (cluster.clone(), api.clone(), denied.downgrade());
            let work = ask(async move { cluster.refusal(&api, namespace.as_deref()).await });
            self._refusal = cx.spawn(async move |this, cx| {
                let answer = work.await;
                let text = SharedString::from(answer.as_ref().map_or_else(ToString::to_string, Clone::clone));
                // The page can be closed before the answer comes.
                _ = this.update(cx, |this, _| answer.is_ok().then(|| this.refusals.insert(place, text.clone())));
                _ = view.update(cx, |view, cx| view.set_details(text, cx));
            });
        }
        denied
    }

    fn render_denied(&self, cluster: &Cluster, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let has_nothing = cluster.kinds.is_empty() && cluster.custom.is_empty() && cluster.checking().is_none();
        let help = has_nothing.then(|| Self::render_help(cluster, cx));
        div().id("denied").size_full().overflow_y_scroll().flex().flex_col().justify_center().children(self.denied.clone()).children(help)
    }

    /// The role of the user allows no list, or Rens does not know where.
    fn render_help(cluster: &Cluster, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let p = pal(cx);
        let names = cluster.namespaces.join(", ");
        let text = if names.is_empty() {
            "Your role does not allow you to list the namespaces of this cluster. Ask your administrator for the names of your namespaces, and add them to Accessible Namespaces in the settings.".to_owned()
        } else {
            format!("Your role does not allow you to list objects in these namespaces: {names}. You can change them in Accessible Namespaces in the settings.")
        };
        div()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(16.))
            .px(px(24.))
            .pb(px(24.))
            .child(div().max_w(px(560.)).text_center().text_color(p.text_color_secondary).child(text))
            .child(Button::new("access-settings").primary().label("Open Settings").on_click(cx.listener(|_, _, _, cx| cx.emit(OpenSettings::Namespaces))))
    }

    /// Stands in place of the cluster before the first connection, and when the connection does not come back.
    fn render_status(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let p = pal(cx);
        let is_open = self.is_ready();
        let failure = match &self.status {
            Status::Connecting => None,
            Status::Failed { is_login, error } => Some((*is_login, "Cannot Connect", error.clone())),
            Status::Ready(_) => self.trouble().map(|t| (t.is_login, "No Connection", t.error.clone())),
        };
        let is_login = failure.as_ref().is_some_and(|(is_login, ..)| *is_login);
        // Rens does not repeat the first connection by itself.
        let (next, can_try) = match self.next_try() {
            _ if !is_open => (None, failure.is_some()),
            Some(seconds) => (Some(format!("Next try in {seconds} s.")), true),
            None => (Some("Connecting ...".to_owned()), false),
        };
        let help = is_login.then(|| format!("If your token or certificate has expired, log in again, for example in a terminal. {}", if is_open { "Rens then connects by itself." } else { "Then click Reconnect." }));
        let content = div()
            .w_full()
            .my_auto()
            .flex()
            .flex_none()
            .flex_col()
            .items_center()
            .gap(px(16.))
            .p(px(24.))
            .text_color(p.text_color_secondary)
            .child(match &failure {
                Some(_) => div().text_color(p.color_error).child(ui::material("cloud_off", 70.)).into_any_element(),
                None => ui::spinner(cx).into_any_element(),
            })
            .child(div().text_size(px(16.)).text_color(p.text_color_accent).child(SharedString::from(self.entry.context.clone())))
            // An open cluster has the text of its page here.
            .when(!is_open, |el| el.child(div().flex().flex_col().items_center().children(self.log.iter().cloned())))
            .children(failure.map(|(is_login, title, error)| {
                div().flex().flex_col().items_center().gap(px(8.)).max_w(px(700.))
                    .child(div().text_size(px(20.)).text_color(p.text_color_accent).child(if is_login { "Login Failed" } else { title }))
                    .child(ui::selectable("connection-error", error).max_h(px(240.)).overflow_y_scroll().text_color(p.color_error).test_support())
            }))
            .children(help.map(|help| div().max_w(px(560.)).text_center().child(help)))
            .children(next)
            .when(can_try, |el| el.child(Button::new("reconnect").primary().label("Reconnect").on_click(cx.listener(|this, _, window, cx| this.reload(window, cx)))));
        div().id("status").size_full().overflow_y_scroll().flex().flex_col().child(content)
    }
}

/// The name the user gave to the cluster, or its context.
pub fn display_name(own: &str, entry: &Entry) -> String {
    if own.is_empty() { entry.context.clone() } else { own.to_owned() }
}

impl Render for ClusterPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let main = pal(cx).main_background;
        let content = match &self.status {
            Status::Connecting | Status::Failed { .. } => self.render_status(cx).into_any_element(),
            // The page, the panel and the tabs stay as they are for the time after that. In a terminal the user can log in again.
            Status::Ready(_) if self.trouble().is_some_and(|t| t.hides_page) => {
                let screen = self.shows_trouble(cx).then(|| div().flex_1().min_h_0().child(self.render_status(cx)));
                div().size_full().flex().flex_col().children(screen).children(self.dock.clone()).into_any_element()
            }
            Status::Ready(cluster) => {
                let cluster = cluster.clone();
                let blue = pal(cx).blue;
                let drawer = self.drawer.as_ref().map(|Panel { view: drawer, .. }| {
                    div().absolute().top_0().right_0().h_full().max_w(relative(0.95)).w(px(self.drawer_width)).child(drawer.clone()).child(
                        div()
                            .id("drawer-edge")
                            .absolute()
                            .left_0()
                            .top_0()
                            .h_full()
                            .w(px(4.))
                            .cursor_col_resize()
                            .hover(move |s| s.bg(blue))
                            .on_drag(ResizeDrawer, |_, _, _, cx| cx.new(|_| Empty)),
                    )
                });
                div()
                    .size_full()
                    .relative()
                    .flex()
                    .on_drag_move(cx.listener(|this, event: &DragMoveEvent<ResizeDrawer>, _, cx| {
                        this.drawer_width = ui::unzoomed(event.bounds.right() - event.event.position.x).max(300.);
                        cx.notify();
                    }))
                    .on_drag_move(cx.listener(|this, event: &DragMoveEvent<ResizeSidebar>, _, cx| {
                        this.sidebar_width = ui::unzoomed(event.event.position.x - event.bounds.left()).clamp(120., 600.);
                        cx.notify();
                    }))
                    .on_drop(cx.listener(|this, _: &ResizeSidebar, _, cx| {
                        let width = this.sidebar_width;
                        store(cx).update(cx, |store, cx| store.change_view(&this.entry.id, cx, |view| view.sidebar_width = width));
                    }))
                    .child(self.render_sidebar(&cluster, cx))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .flex()
                            .flex_col()
                            .when(!self.dock.as_ref().is_some_and(|d| d.read(cx).is_full()), |el| {
                                let page = div().id("page").flex_1().min_h_0().flex().flex_col().on_click(cx.listener(|this, _, window, cx| this.click_page(window, cx)));
                                el.child(page.children(self.render_tabs(&cluster, cx)).child(match (&self.list, &self.overview) {
                                    _ if self.page == favorites::PAGE => self.render_favorites(&cluster, cx).into_any_element(),
                                    (Some(list), _) => div().flex_1().min_h_0().p(px(16.)).child(list.clone()).into_any_element(),
                                    (None, Some(Overview::Cluster(page))) => div().flex_1().min_h_0().child(page.clone()).into_any_element(),
                                    (None, Some(Overview::Workloads(page))) => div().flex_1().min_h_0().child(page.clone()).into_any_element(),
                                    (None, None) if self.waits => Self::render_wait(&cluster, cx).into_any_element(),
                                    (None, None) if self.denied.is_some() => self.render_denied(&cluster, cx).into_any_element(),
                                    (None, None) => div().flex_1().p(px(16.)).children(self.log.last().cloned()).into_any_element(),
                                }))
                            })
                            .children(self.dock.clone()),
                    )
                    .children(drawer)
                    .children(self.menu.as_ref().map(|(menu, at, _)| {
                        // The shadow of the window takes no clicks.
                        let margin = px(8.) + gpui_kit::component::window_paddings(window).bottom;
                        deferred(anchored().position(*at).snap_to_window_with_margin(margin).child(menu.clone())).with_priority(1)
                    }))
                    .into_any_element()
            }
        };
        div().size_full().bg(main).child(content)
    }
}
