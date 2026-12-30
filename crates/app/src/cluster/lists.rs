//! The open list: where its rows come from, what is kept, and what a click in it does.

use super::*;

impl ClusterPane {
    /// Opens a list and saves what the user changes in it.
    pub(super) fn show_list(&mut self, list: Entity<ListView>, table: String, rows: Rows, window: &mut Window, cx: &mut Context<Self>) {
        self.close_list(cx);
        self._list_events.push(cx.subscribe_in(&list, window, move |this, list, event, window, cx| this.on_list_event(&table, &rows, list, event, window, cx)));
        self.list = Some(list);
        cx.notify();
    }

    pub(super) fn open_forwards(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let layout = self.layout(forwards::TABLE, cx);
        let list = cx.new(|cx| ListView::new(FORWARDS_TITLE, forwards::columns(), layout, window, cx));
        self.show_list(list, forwards::TABLE.into(), Rows::Forwards, window, cx);
        self.show_forwards(cx);
    }

    pub(super) fn show_forwards(&self, cx: &mut Context<Self>) {
        let (Some(list), Some(dock)) = (&self.list, &self.dock) else { return };
        let rows = dock.read(cx).forwards(cx).iter().map(|(f, active)| forwards::row(f, *active)).collect();
        list.update(cx, |list, cx| list.update_rows(Update::Reset(None, rows), cx));
    }

    /// Ends all that the open page asks the cluster for.
    pub(super) fn close_list(&mut self, cx: &App) {
        if let (Some(list), Some((table, namespaces))) = (self.list.take(), self.keeps.take())
            && let Some(rows) = list.read(cx).loaded_rows()
        {
            self.kept.put(table, namespaces, rows);
        }
        self.overview = None;
        self.open = None;
        self.place.clear();
        self.waits = false;
        self.denied = None;
        self._refusal = Task::ready(());
        self.releases.clear();
        self.charts.clear();
        self._watch = Task::ready(());
        self._extra.clear();
        self._list_events.clear();
    }

    /// The metrics with the settings of now.
    pub(super) fn source(&mut self, cluster: &Cluster, cx: &App) -> Arc<Prometheus> {
        let settings = store(cx).read(cx).settings(&self.entry.id).preferences;
        let source = match &self.source {
            Some(source) if source.is_for(&settings) => source.clone(),
            _ => self.source.insert(Arc::new(Prometheus::new(cluster.client.clone(), settings))).clone(),
        };
        source.look_in(cluster);
        source
    }

    /// The namespaces that the user chose.
    pub(super) fn selected(&self, cluster: &Cluster, cx: &App) -> Vec<String> {
        let selected = self.namespaces.read(cx).selected.clone();
        // Without the right to list namespaces, `all` means the ones that are known.
        if selected.is_empty() && cluster.namespaces_are_fixed { cluster.namespaces.clone() } else { selected }
    }

    /// The part of these namespaces where the user may list the kind. `None` when there is none.
    pub(super) fn query(&self, cluster: &Cluster, kind: &Kind, cx: &App) -> Option<Query> {
        cluster.query(kind, &self.selected(cluster, cx))
    }

    /// The CPU and the memory of the pods, from metrics-server, and the newest warning of each pod with issues.
    pub(super) fn follow_pods(&self, cluster: &Cluster, query: &Query, kind: &Kind, list: &Entity<ListView>, cx: &mut Context<Self>) -> Vec<Task<()>> {
        // There are no usages before the first answer.
        type Known = Rc<RefCell<(Option<Arc<Usages>>, Arc<PodWarnings>)>>;
        let (Some(cpu), Some(memory), Some(warning)) = (kind.column("cpuUsage"), kind.column("memoryUsage"), kind.column("warning")) else { return Vec::new() };
        let fill = move |known: &Known, list: &WeakEntity<ListView>, cx: &mut AsyncApp| {
            let (usages, texts) = known.borrow().clone();
            let fill = move |row: &mut Row| {
                if let Some(usages) = &usages {
                    fill_pod(row, cpu, memory, usages);
                }
                fill_warning(row, warning, &texts);
            };
            list.update(cx, |list, cx| list.set_fill(fill, cx)).is_ok()
        };
        let known = Known::default();
        let poll = cx.spawn({
            let (known, client, query, list) = (known.clone(), cluster.client.clone(), query.clone(), list.downgrade());
            async move |this, cx| {
                loop {
                    let (client, query) = (client.clone(), query.clone());
                    // Without metrics-server the cells say that there is no number.
                    let usages = ask(async move { usage::pods(&client, &query.namespaces, &query.fallback).await }).await.unwrap_or_default();
                    known.borrow_mut().0 = Some(Arc::new(usages));
                    if !fill(&known, &list, cx) || !Self::pause(&this, 10, cx).await {
                        return;
                    }
                }
            }
        });
        let events = cluster.kind("", "Event").and_then(|events| Some((events.clone(), cluster.query(events, &query.namespaces)?)));
        let Some((events, query)) = events else { return vec![poll] };
        let query = Query { fields: "type=Warning,involvedObject.kind=Pod".into(), ..query };
        // Without the right to read events, the tip has only what the pod says.
        let mut texts = Gather::<Items<Warning>>::default().with(Some(cluster.follow(events, query, Warning::read)), |s| Some(s)).count(pod_warnings);
        let list = list.downgrade();
        let watch = cx.spawn(async move |_, cx| {
            while let Some(texts) = texts.updates.next().await {
                if texts == *known.borrow().1 {
                    continue;
                }
                known.borrow_mut().1 = Arc::new(texts);
                if !fill(&known, &list, cx) {
                    return;
                }
            }
        });
        vec![poll, watch]
    }

    /// What the nodes have in use, and what their pods ask for.
    pub(super) fn follow_nodes(&mut self, cluster: &Cluster, list: &Entity<ListView>, cx: &mut Context<Self>) -> Vec<Task<()>> {
        const NAMES: [&str; 8] = ["memoryUsage", "workloadMemoryUsage", "memoryCapacity", "memoryAllocatableCapacity", "cpuUsage", "cpuCapacity", "fsUsage", "fsSize"];
        type Numbers = Rc<RefCell<(Arc<(Usages, Answer)>, Option<Arc<HashMap<Box<str>, Requests>>>)>>;
        fn fill(numbers: &Numbers, list: &WeakEntity<ListView>, cx: &mut AsyncApp) -> bool {
            let (used, asked) = numbers.borrow().clone();
            list.update(cx, |list, cx| list.set_fill(move |row| fill_node(row, &used.0, &used.1, asked.as_deref()), cx)).is_ok()
        }
        let numbers = Numbers::default();
        let source = self.source(cluster, cx);
        let poll = cx.spawn({
            let (numbers, list, client) = (numbers.clone(), list.downgrade(), cluster.client.clone());
            async move |this, cx| {
                loop {
                    let (client, source) = (client.clone(), source.clone());
                    let work = ask(async move {
                        let times = Range::Last(300).window(now());
                        // Each of them can be missing in a cluster.
                        let (usages, answer) = futures::join!(usage::nodes(&client), source.ask(&Scope::Nodes, &NAMES, times));
                        Ok((usages.unwrap_or_default(), answer.unwrap_or_default()))
                    });
                    numbers.borrow_mut().0 = Arc::new(work.await.unwrap_or_default());
                    if !fill(&numbers, &list, cx) || !Self::pause(&this, 30, cx).await {
                        return;
                    }
                }
            }
        });
        let Some((pods, all)) = cluster.kind("", "Pod").and_then(|pods| Some((pods.clone(), cluster.query(pods, &[])?))) else { return vec![poll] };
        let pods = cluster.follow(pods, all, Pod::read);
        // Without any pods there is only an error, and the cells stay as they were.
        let mut asked = Gather::<Items<Pod>>::default().with(Some(pods), |s| Some(s)).count(|pods| (!pods.is_empty() || pods.error().is_none()).then(|| requests(pods)));
        let list = list.downgrade();
        let watch = cx.spawn(async move |_, cx| {
            while let Some(asked) = asked.updates.next().await {
                let Some(asked) = asked else { continue };
                numbers.borrow_mut().1 = Some(Arc::new(asked));
                if !fill(&numbers, &list, cx) {
                    return;
                }
            }
        });
        vec![poll, watch]
    }

    /// The used part of each volume.
    fn follow_volumes(&mut self, cluster: &Cluster, kind: &Kind, list: &Entity<ListView>, cx: &mut Context<Self>) -> Vec<Task<()>> {
        let [Some(usage), Some(claim), Some(status)] = ["usage", "claim", "status"].map(|id| kind.column(id)) else { return Vec::new() };
        vec![self.follow_usage(cluster, list, cx, move |list, usages, cx| list.set_fill(move |row| fill_volume(row, [usage, status], Some(claim), &usages), cx))]
    }

    /// Asks for the used part of the volumes. The list has the column `usage` only when there are numbers.
    fn follow_usage(&mut self, cluster: &Cluster, list: &Entity<ListView>, cx: &mut Context<Self>, fill: impl Fn(&mut ListView, Arc<ClaimUsage>, &mut Context<ListView>) + 'static) -> Task<()> {
        list.update(cx, |list, _| list.missing = Some("usage"));
        let (source, list) = (self.source(cluster, cx), list.downgrade());
        cx.spawn(async move |this, cx| {
            let mut had_numbers = false;
            loop {
                let source = source.clone();
                let work = ask(async move { source.ask(&Scope::Claims, &["diskUsage", "diskCapacity"], Range::Last(300).window(now())).await });
                // Without Prometheus there are no numbers.
                let usages = Arc::new(claim_usage(&work.await.unwrap_or_default()));
                had_numbers |= !usages.is_empty();
                let show = |list: &mut ListView, cx: &mut Context<ListView>| {
                    list.missing = None;
                    fill(list, usages, cx);
                };
                if had_numbers && list.update(cx, show).is_err() || !Self::pause(&this, 60, cx).await {
                    return;
                }
            }
        })
    }

    /// A click on something that leads to another place.
    pub(super) fn on_link(&mut self, event: &ListEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            ListEvent::Follow(target) => self.follow(target, window, cx),
            ListEvent::Namespace(name) => {
                self.namespaces.update(cx, |filter, cx| filter.select(vec![name.to_string()], cx));
            }
            ListEvent::EditBinding(binding) => {
                if let Some(target) = self.dock.as_ref().and_then(|d| d.read(cx).target(binding)) {
                    self.create(target.api, Some(binding.clone()), window, cx);
                }
            }
            _ => {}
        }
    }

    /// How the user arranged the list with this id.
    pub(super) fn layout(&self, table: &str, cx: &App) -> Layout {
        let store = store(cx).read(cx);
        let view = store.view(&self.entry.id);
        let toggled = store.state.preferences.hidden_table_columns.iter().find(|(t, _)| t == table).map(|(_, c)| c.clone());
        Layout { sort: view.sort.get(table).cloned(), widths: view.widths.get(table).cloned().unwrap_or_default(), toggled: toggled.unwrap_or_default() }
    }

    fn is_open(&self, table: &str) -> bool {
        self.keeps.as_ref().is_some_and(|(open, _)| open == table)
    }

    /// Reads the usual lists before the user opens them.
    pub(super) fn preload(&mut self, cx: &mut Context<Self>) {
        const KINDS: [(&str, &str); 9] = [("", "Pod"), ("apps", "Deployment"), ("apps", "StatefulSet"), ("apps", "DaemonSet"), ("", "Service"), ("networking.k8s.io", "Ingress"), ("", "Node"), ("batch", "Job"), ("batch", "CronJob")];
        self._preload = cx.spawn(async move |this, cx| {
            // The page on the screen comes first.
            cx.background_executor().timer(Duration::from_secs(1)).await;
            let one = |(group, name): (&'static str, &'static str)| {
                let (this, mut cx) = (this.clone(), cx.clone());
                async move {
                    let asked = this.update(&mut cx, |this, cx| {
                        let Status::Ready(cluster) = &this.status else { return None };
                        let kind = cluster.kind(group, name)?.clone();
                        let query = this.query(cluster, &kind, cx)?;
                        (!this.is_open(&kind.table) && !this.kept.has(&kind.table)).then(|| (cluster.clone(), kind, query))
                    });
                    let Ok(Some((cluster, kind, query))) = asked else { return };
                    let namespaces = query.namespaces.clone();
                    let table = kind.table.to_string();
                    // A list that fails here shows its error when the user opens it.
                    let Ok(Some(rows)) = ask(async move { Ok(cluster.rows(kind, query).await) }).await else { return };
                    _ = this.update(&mut cx, |this, _| {
                        // The user can be faster, and then has newer rows.
                        if !this.is_open(&table) && !this.kept.has(&table) {
                            this.kept.put(table, namespaces, rows);
                        }
                    });
                }
            };
            futures::stream::iter(KINDS).for_each_concurrent(3, one).await;
        });
    }

    pub(super) fn open_kind(&mut self, cluster: &Arc<Cluster>, kind: Arc<Kind>, window: &mut Window, cx: &mut Context<Self>) {
        let table = kind.table.to_string();
        let layout = self.layout(&table, cx);
        let filters = kind.namespaced.then(|| self.namespaces.clone().into());
        let list = cx.new(|cx| {
            let mut list = ListView::new(kind.title.to_string(), kind.columns.to_vec().into(), layout, window, cx);
            list.filters = filters;
            list
        });
        self.show_list(list.clone(), table, Rows::Kind(kind.api.clone()), window, cx);
        self.open = Some(kind.clone());
        self.follow_kind(cluster, kind, &list, cx);
    }

    /// Fills the open list from the namespaces where the role allows it now. Its rows from these namespaces stay.
    pub(super) fn follow_kind(&mut self, cluster: &Arc<Cluster>, kind: Arc<Kind>, list: &Entity<ListView>, cx: &mut Context<Self>) {
        let table = kind.table.to_string();
        self.place = self.place(cx);
        self.show_names(cx);
        let query = self.query(cluster, &kind, cx);
        list.update(cx, |list, cx| list.restart(query.as_ref().map(|query| &*query.namespaces), cx));
        let Some(query) = query else {
            self._watch = Task::ready(());
            self._extra.clear();
            self.keeps = None;
            if cluster.checking().is_some() {
                let error = format!("Rens still checks where your role allows you to list {}.", kind.title);
                return list.update(cx, |list, cx| list.set_error(Some(error.into()), cx));
            }
            let denied = self.refusal(cluster, &kind.api, cx);
            return list.update(cx, |list, cx| list.set_denied(denied, cx));
        };
        let namespaces = query.namespaces.clone();
        // The columns of a custom resource can change.
        if let Some(rows) = self.kept.get(&table, &namespaces).filter(|rows| rows.iter().all(|r| r.cells.len() == kind.columns.len())) {
            list.update(cx, |list, cx| list.update_rows(Update::Change(rows, Vec::new()), cx));
        }
        self.keeps = Some((table.clone(), namespaces.clone()));
        self._extra = match &*table {
            "storage_volume_claims" => self.follow_claims(cluster, &kind, list, cx),
            "workloads_pods" => self.follow_pods(cluster, &query, &kind, list, cx),
            "nodes" => self.follow_nodes(cluster, list, cx),
            "storage_volumes" => self.follow_volumes(cluster, &kind, list, cx),
            _ => Vec::new(),
        };
        if create::is_known(&kind.api.kind) {
            self._extra.push(self.offer_create(cluster, kind.clone(), list, cx));
        }
        // The list of namespaces hides those that the user cannot use.
        let hides = (kind.api.group.is_empty() && kind.api.kind == "Namespace").then(|| cluster.clone());
        let mut rows = cluster.list(kind, query);
        self._watch = cx.spawn({
            let list = list.downgrade();
            async move |this, cx| {
                loop {
                    let mut update = rows.next().await;
                    if let Some(cluster) = &hides {
                        update = update.keep(|row| cluster.shows(&row.name));
                    }
                    let is_complete = matches!(update, Update::Complete);
                    if list.update(cx, |list, cx| list.update_rows(update, cx)).is_err() {
                        return;
                    }
                    if is_complete && this.update(cx, |this, _| this.kept.release(&table, &namespaces)).is_err() {
                        return;
                    }
                }
            }
        });
    }

    /// Shows the button that makes a new object, when the role of the user allows it.
    fn offer_create(&self, cluster: &Cluster, kind: Arc<Kind>, list: &Entity<ListView>, cx: &mut Context<Self>) -> Task<()> {
        let mut namespaces = self.selected(cluster, cx);
        if namespaces.is_empty() {
            namespaces.clone_from(&cluster.namespaces);
        }
        let (cluster, list) = (cluster.clone(), list.downgrade());
        cx.spawn(async move |_, cx| {
            let tip = format!("Create {}", kind.api.kind);
            if ask(async move { Ok(cluster.may_create(&kind, &namespaces).await) }).await.unwrap_or(true) {
                // The list can be closed before the answer comes.
                _ = list.update(cx, |list, cx| {
                    list.add = Some(tip.into());
                    cx.notify();
                });
            }
        })
    }

    /// The pods of each claim, for the list of claims. The API does not have them in the claim.
    pub(super) fn follow_claims(&mut self, cluster: &Cluster, kind: &Kind, list: &Entity<ListView>, cx: &mut Context<Self>) -> Vec<Task<()>> {
        // There are no pods and no usages before the first answers.
        type Known = Rc<RefCell<(Option<Arc<ClaimPods>>, Arc<ClaimUsage>)>>;
        let [Some(column), Some(usage), Some(status)] = ["pods", "usage", "status"].map(|id| kind.column(id)) else { return Vec::new() };
        let fill = move |known: &Known, list: &mut ListView, cx: &mut Context<ListView>| {
            let (names, usages) = known.borrow().clone();
            let fill = move |row: &mut Row| {
                fill_volume(row, [usage, status], None, &usages);
                if let (Some(names), Some(cell)) = (&names, row.cells.get_mut(column)) {
                    *cell = Cell::text(names.get(&(row.namespace.clone(), row.name.clone())).cloned().unwrap_or_default());
                }
            };
            list.set_fill(fill, cx);
        };
        let known = Known::default();
        let poll = self.follow_usage(cluster, list, cx, {
            let known = known.clone();
            move |list, usages, cx| {
                known.borrow_mut().1 = usages;
                fill(&known, list, cx);
            }
        });
        let Some((pods, query)) = cluster.kind("", "Pod").and_then(|pods| Some((pods.clone(), self.query(cluster, pods, cx)?))) else { return vec![poll] };
        // After a failure the column stays as it was. The list of claims shows an error of its own.
        let mut names = Gather::<Items<Pod>>::default().with(Some(cluster.follow(pods, query, Pod::read)), |s| Some(s)).count(claim_pods);
        let list = list.downgrade();
        let watch = cx.spawn(async move |_, cx| {
            while let Some(names) = names.updates.next().await {
                known.borrow_mut().0 = Some(Arc::new(names));
                if list.update(cx, |list, cx| fill(&known, list, cx)).is_err() {
                    return;
                }
            }
        });
        vec![poll, watch]
    }

    pub(super) fn on_list_event(&mut self, table: &str, rows: &Rows, list: &Entity<ListView>, event: &ListEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            ListEvent::Menu(row, at) => {
                let Some(dock) = self.dock.clone() else { return };
                let menu = match rows {
                    Rows::Kind(api) => {
                        if let Some(target) = self.target_of(api, row) {
                            self.ask_menu(target, *at, window, cx);
                        }
                        None
                    }
                    Rows::Forwards => forwards::popup(&dock, &row.uid, window, cx),
                    Rows::Releases => {
                        if let Some(release) = self.releases.get(&row.uid).cloned() {
                            self.ask_release_menu(release, *at, window, cx);
                        }
                        None
                    }
                    Rows::Charts => None,
                };
                if let Some(menu) = menu {
                    self.show_menu(menu, *at, window, cx);
                }
            }
            ListEvent::Add => {
                if let Rows::Kind(api) = rows {
                    self.create(api.clone(), None, window, cx);
                }
            }
            ListEvent::EditBinding(_) => {}
            ListEvent::Remove(marked) => {
                let Some(dock) = self.dock.clone() else { return };
                match rows {
                    Rows::Kind(api) => {
                        let targets = marked.iter().filter_map(|row| self.target_of(api, row)).collect();
                        dock.update(cx, |dock, cx| dock.remove_all(targets, window, cx));
                    }
                    Rows::Forwards => {
                        let keys = marked.iter().map(|r| r.uid.to_string()).collect();
                        dock.update(cx, |dock, cx| dock.remove_forwards(keys, window, cx));
                    }
                    Rows::Releases => {
                        let releases = marked.iter().filter_map(|r| self.releases.get(&r.uid).cloned()).collect();
                        dock.update(cx, |dock, cx| dock.uninstall(releases, window, cx));
                    }
                    Rows::Charts => {}
                }
            }
            ListEvent::Open(row) => {
                let (list, rows, row) = (list.clone(), rows.clone(), row.clone());
                self.leave_drawer(window, cx, move |this, window, cx| this.open_row(&list, &rows, &row, window, cx));
            }
            ListEvent::Close => self.ask_close_drawer(window, cx),
            ListEvent::Follow(target) => self.follow(target, window, cx),
            ListEvent::Namespace(name) => {
                self.namespaces.update(cx, |filter, cx| filter.select(vec![name.to_string()], cx));
            }
            ListEvent::Layout => {
                let layout = list.read(cx).layout.clone();
                store(cx).update(cx, |store, cx| {
                    store.change(cx, |state| {
                        let view = state.views.entry(self.entry.id.clone()).or_default();
                        if let Some(sort) = layout.sort {
                            view.sort.insert(table.to_owned(), sort);
                        }
                        view.widths.insert(table.to_owned(), layout.widths);
                        let hidden = &mut state.preferences.hidden_table_columns;
                        hidden.retain(|(t, _)| t != table);
                        if !layout.toggled.is_empty() {
                            hidden.push((table.to_owned(), layout.toggled));
                        }
                    });
                });
            }
        }
    }

    /// Opens the details of a row.
    fn open_row(&mut self, list: &Entity<ListView>, rows: &Rows, row: &Arc<Row>, window: &mut Window, cx: &mut Context<Self>) {
        list.update(cx, |list, cx| list.set_open(Some(row.uid.clone()), cx));
        match rows {
            Rows::Kind(api) => {
                let target = ObjectRef {
                    api_version: api.api_version.as_str().into(),
                    kind: api.kind.as_str().into(),
                    namespace: row.namespace.clone(),
                    name: row.name.clone(),
                };
                self.follow(&target, window, cx);
            }
            // A forward has no details of its own, so its object opens.
            Rows::Forwards => {
                let forward = self.dock.as_ref().and_then(|dock| dock.read(cx).forward(&row.uid, cx));
                if let Some((forward, _)) = forward {
                    self.follow(&forwards::target(&forward), window, cx);
                }
            }
            Rows::Releases => {
                let (Status::Ready(cluster), Some(dock), Some(release)) = (&self.status, &self.dock, self.releases.get(&row.uid)) else { return };
                let (cluster, dock, release) = (cluster.clone(), dock.clone(), release.clone());
                let view = cx.new(|cx| ReleaseDrawer::new(dock, cluster, release, window, cx));
                self.show_panel(&view, window, cx);
                if let Some(panel) = &mut self.drawer {
                    panel.release = Some(view);
                }
            }
            Rows::Charts => {
                let (Some(dock), Some(chart)) = (self.dock.clone(), self.charts.get(&row.uid)) else { return };
                let view = cx.new(|cx| ChartDrawer::new(dock, chart, window, cx));
                self.show_panel(&view, window, cx);
            }
        }
    }

    pub(super) fn target_of(&self, api: &ApiResource, row: &Row) -> Option<Target> {
        let Status::Ready(cluster) = &self.status else { return None };
        Some(Target { client: cluster.client.clone(), api: api.clone(), namespace: row.namespace.as_deref().map(Into::into), name: row.name.to_string(), uid: Some(row.uid.to_string()).filter(|uid| !uid.is_empty()) })
    }

    pub(super) fn show_menu(&mut self, menu: Entity<PopupMenu>, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&menu.focus_handle(cx), cx);
        let closed = cx.subscribe(&menu, |this, _, _: &DismissEvent, cx| {
            this.menu = None;
            cx.notify();
        });
        self.menu = Some((menu, at, closed));
        cx.notify();
    }

    /// The menu needs to know what the user may do.
    fn ask_release_menu(&mut self, release: Arc<Release>, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Status::Ready(cluster) = &self.status else { return };
        let (cluster, asked) = (cluster.clone(), release.clone());
        let work = ask(async move { Ok(cluster.ask_release_rights(&asked).await) });
        self._menu = cx.spawn_in(window, async move |this, cx| {
            // Without an answer the server says no later.
            _ = work.await;
            // The cluster can be disconnected before the answer comes.
            _ = this.update_in(cx, |this, window, cx| {
                if let Some(menu) = this.dock.clone().and_then(|dock| helm::popup(&dock, &release, window, cx)) {
                    this.show_menu(menu, at, window, cx);
                }
            });
        });
    }

    /// The menu depends on the state of the object, so the object is read first.
    pub(super) fn ask_menu(&mut self, target: Target, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Status::Ready(cluster) = &self.status else { return };
        let cluster = cluster.clone();
        let work = ask(async move {
            let object = target.get().await?;
            cluster.ask_rights(&object).await;
            Ok(object)
        });
        self._menu = cx.spawn_in(window, async move |this, cx| {
            let object = work.await;
            // The cluster can be disconnected before the answer comes.
            _ = this.update_in(cx, |this, window, cx| match (object, &this.dock) {
                (Ok(object), Some(dock)) => {
                    let menu = act::popup(dock, object, window, cx);
                    this.show_menu(menu, at, window, cx);
                }
                (Err(error), _) => window.push_notification(Notification::error(error.to_string()), cx),
                (_, None) => {}
            });
        });
    }
}
