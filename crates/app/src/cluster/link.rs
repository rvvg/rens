//! The connection of a cluster: the first one, the checks and the return after a loss.

use super::*;

/// The connection is lost.
pub struct Trouble {
    pub since: i64,
    pub error: SharedString,
    /// The kubeconfig has another address. What is open here must not change the cluster there.
    pub moved: bool,
    /// The cluster does not accept the user, or a program did not get the credentials.
    pub(super) is_login: bool,
    /// Nobody expects the connection back soon, so the error stands in place of the page until the connection works.
    pub(super) hides_page: bool,
    tries: usize,
}

/// Seconds between the tries to connect again.
const DELAYS: [u64; 5] = [2, 5, 10, 20, 30];

/// Seconds between the checks of a connection that works.
const CHECK: u64 = 10;

/// The same for a cluster that is not on the screen.
const HIDDEN: u64 = 60;

/// A page goes on at least so long before it starts again with the namespaces that Rens found. Each time it is twice as long, because the new lists cost time.
pub(super) const PACE: Duration = Duration::from_secs(1);

/// What Rens knows about the connection.
pub(super) struct Health {
    trouble: Option<Trouble>,
    /// The last time that the connection was checked.
    checked: Instant,
    checking: bool,
    /// The last check started because a forward ended.
    asked: bool,
}

impl Default for Health {
    fn default() -> Self {
        Self { trouble: None, checked: Instant::now(), checking: false, asked: false }
    }
}

/// What to do about a forward that ended.
#[derive(Debug, PartialEq)]
enum Step {
    Wait,
    /// The connection can be lost.
    Check,
    /// The connection works, so the forward ended for another reason.
    Report,
}

impl Health {
    /// Seconds until the next check.
    fn left(&self, is_seen: bool) -> u64 {
        let wait = self.trouble.as_ref().map_or(CHECK, |t| DELAYS[t.tries.min(DELAYS.len() - 1)]);
        let wait = if is_seen { wait } else { wait.max(HIDDEN) };
        wait.saturating_sub(self.checked.elapsed().as_secs())
    }

    /// The connection is broken, and a new one is on its way.
    fn lose(&mut self, error: String) {
        let (since, hides_page) = self.trouble.as_ref().map_or_else(|| (now(), false), |t| (t.since, t.hides_page));
        // Only a try to connect can tell a refused login from a network that is gone.
        self.trouble = Some(Trouble { since, error: error.into(), moved: false, is_login: false, hides_page, tries: 0 });
    }

    /// Notes the result of a check or of a try to connect. `true` when the user must see it.
    fn end(&mut self, result: rens_core::Result<()>) -> bool {
        (self.checking, self.checked) = (false, Instant::now());
        let old = self.trouble.take();
        let changed = old.is_some() || result.is_err();
        self.trouble = result.err().map(|error| {
            let (moved, is_login) = (matches!(error, rens_core::Error::Moved(_)), matches!(error, rens_core::Error::Login(_)));
            let tries = old.as_ref().map_or(0, |t| t.tries + 1);
            Trouble {
                since: old.as_ref().map_or_else(now, |t| t.since),
                moved,
                is_login,
                hides_page: !moved && (is_login || tries >= DELAYS.len() || old.is_some_and(|t| t.hides_page)),
                error: error.to_string().into(),
                tries,
            }
        });
        changed
    }

    /// A forward often ends before Rens knows that the connection is lost. Then it starts again later.
    /// Only a check that starts after the end can tell.
    fn next_step(&mut self, has_ended: impl FnOnce() -> bool) -> Step {
        if self.trouble.is_some() || self.checking {
            self.asked &= self.trouble.is_none();
            return Step::Wait;
        }
        self.asked = !self.asked && has_ended();
        if self.asked { Step::Check } else { Step::Report }
    }
}

/// The settings that say what Rens asks the cluster for.
fn place(settings: &ClusterSettings) -> (Vec<String>, bool) {
    (settings.accessible_namespaces.clone(), settings.preferences.skip_namespace_authorization_check)
}

impl ClusterPane {
    pub fn connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.status = Status::Connecting;
        self._refresh = Task::ready(());
        self._link = Task::ready(());
        self.health = Health::default();
        self._names = Task::ready(());
        self._preload = Task::ready(());
        (self._check, self.checks) = (Task::ready(()), false);
        self.log.clear();
        self.close_list(cx);
        self.kept = Kept::default();
        self.customs.clear();
        self.refusals.clear();
        self.source = None;
        self.drawer = None;
        self.menu = None;
        self.dock = None;
        store(cx).update(cx, |store, cx| store.retry_env(cx));
        let store = store(cx).read(cx);
        // The address in the kubeconfig can be another one now.
        if let Some(entry) = store.entries.iter().find(|e| e.id == self.entry.id) {
            self.entry = entry.clone();
        }
        let (settings, env, entry) = (store.settings(&self.entry.id), store.env(), self.entry.clone());
        self.checked = place(&settings);
        let (progress, mut texts) = mpsc::unbounded::<String>();
        self._connect = cx.spawn_in(window, async move |this, cx| {
            let work = async move {
                let env = env.await.map_err(|e| rens_core::Error::Invalid(e.to_string()))?;
                let connected = ask(async move {
                    connect(&entry.path, &entry.context, &settings, &env, |text| {
                        // The screen can be closed before the connection is ready.
                        _ = progress.unbounded_send(text.to_owned());
                    })
                    .await
                });
                connected.await
            };
            let show = async {
                while let Some(text) = texts.next().await {
                    _ = this.update(cx, |this, cx| {
                        this.log.push(text.into());
                        cx.notify();
                    });
                }
            };
            let (result, ()) = futures::join!(work, show);
            _ = this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(cluster) => {
                        let cluster = Arc::new(cluster);
                        this.open_dock(Link { cluster: cluster.clone(), entry: this.entry.clone() }, window, cx);
                        this.status = Status::Ready(cluster.clone());
                        this.follow_names(&cluster, cx);
                        this.refresh(false, window, cx);
                        this.reopen(window, cx);
                        this.preload(cx);
                    }
                    Err(error) => this.status = Status::Failed { is_login: matches!(error, rens_core::Error::Login(_)), error: error.to_string().into() },
                }
                cx.notify();
            });
        });
    }

    /// Keeps the names in the namespace filter up to date.
    pub(super) fn follow_names(&mut self, cluster: &Cluster, cx: &mut Context<Self>) {
        self.names = cluster.all_namespaces();
        self.show_names(cx);
        self._names = Task::ready(());
        let Some(kind) = cluster.kind("", "Namespace").filter(|_| !cluster.namespaces_are_fixed).cloned() else { return };
        let mut updates = cluster.list(kind, Query::default());
        self._names = cx.spawn(async move |this, cx| {
            let mut rows = Items::default();
            loop {
                // After a failure the names stay as they were.
                if rows.apply(updates.next().await).is_err() {
                    continue;
                }
                let mut names: Vec<_> = rows.iter().map(|row| row.name.to_string()).collect();
                names.sort_unstable();
                let shown = this.update(cx, |this, cx| {
                    this.names = names;
                    this.show_names(cx);
                });
                if shown.is_err() {
                    return;
                }
            }
        });
    }

    /// Puts the namespaces that the page can show into the filter.
    pub(super) fn show_names(&self, cx: &mut Context<Self>) {
        let Status::Ready(cluster) = &self.status else { return };
        let kind = match &self.open {
            None if self.page == RELEASES => [cluster.helm_storage(), "Secret", "ConfigMap"].iter().find_map(|name| cluster.kind("", name)),
            open => open.as_ref().filter(|kind| kind.namespaced),
        };
        let all = self.names.iter().filter(|name| kind.map_or_else(|| cluster.shows(name), |kind| cluster.shows_in(&kind.api, name))).cloned().collect();
        let checked = cluster.checking().filter(|(checked, all)| checked < all);
        self.namespaces.update(cx, |filter, cx| {
            if (&filter.all, filter.checked) != (&all, checked) {
                (filter.all, filter.checked) = (all, checked);
                cx.notify();
            }
        });
    }

    /// The cluster with other rights. The lists of the page go on.
    fn set_cluster(&mut self, cluster: Arc<Cluster>, cx: &mut Context<Self>) {
        if let Some(dock) = &self.dock {
            dock.update(cx, |dock, cx| {
                dock.link.iter_mut().for_each(|link| link.cluster = cluster.clone());
                // An open panel asks again what the user may do.
                cx.notify();
            });
        }
        if let Some(source) = &self.source {
            source.look_in(&cluster);
        }
        self.status = Status::Ready(cluster);
        cx.notify();
    }

    /// The kind whose rights the page needs first.
    fn focus(&self, cluster: &Cluster) -> Option<ApiResource> {
        let (group, name) = match &*self.page {
            CLUSTER | WORKLOADS => ("", "Pod"),
            RELEASES => ("", cluster.helm_storage()),
            page => page.split_once('/')?,
        };
        cluster.served(group, name).cloned()
    }

    /// Where the open page looks for its objects with the rights of now.
    pub(super) fn place(&self, cx: &App) -> Vec<Place> {
        let Status::Ready(cluster) = &self.status else { return Vec::new() };
        let selected = self.selected(cluster, cx);
        let names = |query: Option<Query>| query.map(|query| query.namespaces);
        if let Some(kind) = &self.open {
            let query = names(cluster.query(kind, &selected));
            // A page without a place says whether the check goes on.
            let is_open = query.is_none() && cluster.checking().is_some();
            // The page of the namespaces hides some of its rows, and the button for a new object needs a namespace.
            return vec![query, is_open.then(Vec::new), Some(cluster.namespaces.clone())];
        }
        let own = |group: &str, name: &str, selected: &[String]| cluster.kind(group, name).and_then(|kind| names(cluster.own_query(kind, selected)));
        match (&self.overview, &*self.page) {
            (Some(Overview::Cluster(_)), _) => ["Node", "Pod", "Event"].map(|name| own("", name, &[])).into(),
            (Some(Overview::Workloads(_)), _) => WORKLOAD_KINDS.iter().map(|(group, name, ..)| (*group, *name)).chain([("", "Pod"), ("", "Event")]).map(|(group, name)| own(group, name, &selected)).collect(),
            (None, RELEASES) => ["Secret", "ConfigMap"].map(|name| cluster.kind("", name).and_then(|kind| names(cluster.query(kind, &selected)))).into(),
            _ => Vec::new(),
        }
    }

    /// Finds the rest of what the role allows, while the user already works. The page on the screen comes first.
    pub(super) fn check_rights(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The check that runs sees the new page at its next step.
        if std::mem::replace(&mut self.checks, true) {
            return;
        }
        self._check = cx.spawn_in(window, async move |this, cx| {
            loop {
                let asked = this.update(cx, |this, _| match &this.status {
                    Status::Ready(cluster) => Some((cluster.clone(), this.focus(cluster), this.page.clone())),
                    _ => None,
                });
                let Ok(Some((cluster, focus, page))) = asked else { return };
                let new = ask(async move { Ok(cluster.check(focus.as_ref()).await) }).await.ok().flatten();
                let goes_on = this.update_in(cx, |this, window, cx| {
                    let is_last = new.is_none();
                    if let Some(new) = new {
                        this.set_cluster(Arc::new(new), cx);
                        this.show_names(cx);
                    }
                    if is_last || this.pace.0.elapsed() >= this.pace.1 {
                        this.restart_page(window, cx);
                    }
                    // Another page can have questions of its own.
                    this.checks = !is_last || this.page != page;
                    this.checks
                });
                if !goes_on.unwrap_or_default() || !Self::pause(&this, 0, cx).await {
                    return;
                }
            }
        });
    }

    /// Starts the lists of the page again when its place is another one now. The search and the rows stay.
    fn restart_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Status::Ready(cluster) = &self.status else { return };
        let cluster = cluster.clone();
        if self.waits || self.denied.is_some() && !matches!(gate(&cluster, &self.page), Gate::Refused(_)) {
            return self.reopen(window, cx);
        }
        if self.place(cx) == self.place {
            return;
        }
        let next = self.pace.1 * 2;
        match (self.list.clone(), self.open.clone()) {
            (Some(list), Some(kind)) => self.follow_kind(&cluster, kind, &list, cx),
            (Some(list), None) => self.follow_releases(&cluster, &list, window, cx),
            _ => self.reopen(window, cx),
        }
        self.pace = (Instant::now(), next);
    }

    pub(super) fn open_dock(&mut self, link: Link, window: &mut Window, cx: &mut Context<Self>) {
        let dock = cx.new(|cx| Dock::new(Some(link), cx));
        dock.update(cx, |dock, cx| dock.restart_forwards(window, cx));
        let changed = cx.observe(&dock, |this, _, cx| {
            if this.page == FORWARDS {
                this.show_forwards(cx);
            }
            cx.notify();
        });
        let asked = cx.subscribe_in(&dock, window, |this, _, ShowRelease { namespace, name }, window, cx| {
            this.wanted = Some(format!("{namespace}/{name}"));
            let selected = this.namespaces.read(cx).selected.clone();
            if !selected.is_empty() && !selected.contains(namespace) {
                this.namespaces.update(cx, |filter, cx| filter.select(vec![namespace.clone()], cx));
            }
            if this.page == RELEASES { this.show_wanted(window, cx) } else { this.navigate(RELEASES.into(), window, cx) }
        });
        self._dock = Some([changed, asked]);
        self.dock = Some(dock);
    }

    /// Ends all programs of the cluster, because the app quits.
    pub fn stop(&mut self, cx: &mut Context<Self>) {
        if let Some(dock) = &self.dock {
            dock.update(cx, |dock, _| dock.stop());
        }
    }

    pub fn check_forwards(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(dock) = self.dock.clone() {
            match self.health.next_step(|| dock.update(cx, |dock, _| dock.has_ended_forwards())) {
                Step::Wait => {}
                Step::Check => self.try_link(false, window, cx),
                Step::Report => dock.update(cx, |dock, cx| dock.check_forwards(window, cx)),
            }
        }
    }

    pub fn trouble(&self) -> Option<&Trouble> {
        self.health.trouble.as_ref()
    }

    /// The error stands in place of the page. Tabs in full size leave no room for it.
    pub fn shows_trouble(&self, cx: &App) -> bool {
        self.trouble().is_some_and(|t| t.hides_page) && !self.dock.as_ref().is_some_and(|d| d.read(cx).is_full())
    }

    /// Seconds until the next try to connect. `None` while a try runs.
    pub fn next_try(&self) -> Option<u64> {
        (!self.health.checking).then(|| self.health.left(self.is_seen()))
    }

    fn is_seen(&self) -> bool {
        self.seen.elapsed() < Duration::from_secs(3)
    }

    /// Runs each second. After a sleep of the computer the old connection is dead, but the system does not say so.
    pub fn check_link(&mut self, awake: bool, window: &mut Window, cx: &mut Context<Self>) {
        match &self.status {
            Status::Ready(_) if awake || self.health.left(self.is_seen()) == 0 => self.try_link(awake, window, cx),
            // Perhaps there was no network before.
            Status::Failed { .. } if awake => self.connect(window, cx),
            _ => {}
        }
    }

    /// Checks the connection, and makes a new one when it is broken or when `renew` asks for it.
    pub fn try_link(&mut self, renew: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Status::Ready(cluster) = &self.status else { return };
        if self.health.checking && !renew {
            return;
        }
        let link = cluster.connection.clone();
        let is_broken = renew || self.health.trouble.is_some();
        self.health.checking = true;
        self._link = cx.spawn_in(window, async move |this, cx| {
            let mut result = Ok(());
            if !is_broken {
                let link = link.clone();
                result = ask(async move { link.check().await }).await;
            }
            if is_broken || result.is_err() {
                link.close();
                let error = match &result {
                    Err(error) => Some(error.to_string()),
                    Ok(()) => renew.then(|| "The computer was asleep.".to_owned()),
                };
                if let Some(error) = error {
                    // The user sees this while Rens connects again.
                    _ = this.update(cx, |this, cx| {
                        this.health.lose(error);
                        cx.notify();
                    });
                }
                result = run(async move { link.restore().await }).await;
                if result.is_ok() {
                    // Their programs can wait for the old connection without an end.
                    _ = this.update_in(cx, |this, window, cx| {
                        if let Some(dock) = &this.dock {
                            dock.update(cx, |dock, cx| dock.renew_forwards(window, cx));
                        }
                    });
                }
            }
            // The pane can be closed before the answer comes.
            _ = this.update(cx, |this, cx| {
                if this.health.end(result) {
                    cx.notify();
                }
            });
        });
    }

    /// The user changed where Rens looks for objects. The connection and all tabs stay.
    pub(super) fn check_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let now = place(&store(cx).read(cx).settings(&self.entry.id));
        if self.is_ready() && now != self.checked {
            self.checked = now;
            self.refresh(true, window, cx);
        }
    }

    /// Finds new kinds and new permissions while the cluster stays connected. With `at_once` the first time is now, and then the page opens again.
    pub(super) fn refresh(&mut self, at_once: bool, window: &mut Window, cx: &mut Context<Self>) {
        self._refresh = cx.spawn_in(window, async move |this, cx| {
            let mut at_once = at_once;
            while at_once || Self::pause(&this, REFRESH, cx).await {
                let reopens = std::mem::take(&mut at_once);
                let asked = this.update(cx, |this, cx| match &this.status {
                    Status::Ready(cluster) => Some((cluster.clone(), store(cx).read(cx).settings(&this.entry.id), this.focus(cluster))),
                    _ => None,
                });
                let Ok(Some((cluster, settings, focus))) = asked else { return };
                let cluster = match ask(async move { cluster.refresh(&settings, focus.as_ref()).await }).await {
                    Ok(cluster) => Arc::new(cluster),
                    // The next try can be better. Until then the old list stays.
                    Err(error) => {
                        if reopens {
                            // The user waits for the answer.
                            _ = this.update_in(cx, |_, window, cx| window.push_notification(Notification::error(format!("Rens could not check your permissions: {error}")), cx));
                        }
                        continue;
                    }
                };
                _ = this.update_in(cx, |this, window, cx| {
                    this.set_cluster(cluster.clone(), cx);
                    this.follow_names(&cluster, cx);
                    this.customs.clear();
                    this.refusals.clear();
                    // The check that runs has the old answers.
                    this.checks = false;
                    if reopens {
                        this.reopen(window, cx);
                    }
                    this.check_rights(window, cx);
                });
            }
        });
    }

    /// Waits before the next question. A cluster that is not on the screen asks nothing. `false` means that the pane is closed.
    pub(super) async fn pause(this: &WeakEntity<Self>, seconds: u64, cx: &mut AsyncApp) -> bool {
        cx.background_executor().timer(Duration::from_secs(seconds)).await;
        loop {
            match this.update(cx, |this, _| this.seen.elapsed() < Duration::from_secs(3)) {
                Ok(true) => return true,
                Ok(false) => cx.background_executor().timer(Duration::from_secs(1)).await,
                Err(_) => return false,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    use gpui_kit::{AppContext, Entity, TestAppContext, WindowHandle, test::TestWindowExt as _};
    use rens_core::Error;
    use rens_core::json::Json;
    use rens_core::kubeconfig::Entry;
    use serde_json::{Value, json};

    use super::{CLUSTER, ClusterPane, Health, RELEASES, Range, Scope, Status, Step, WORKLOADS};
    use crate::metrics::Feed;

    /// An API server with five namespaces. The user has the services everywhere, the pods of `n1` by a role, those of `n3` by a webhook, which answers only after `told`, and a custom resource in `n2`.
    /// The nodes need `granted`, and nobody may list the secrets. `refused` counts the questions for the list of the secrets.
    #[derive(Default)]
    struct Role {
        told: AtomicBool,
        granted: AtomicBool,
        refused: AtomicUsize,
        /// The server does not accept the user.
        expired: AtomicBool,
    }

    fn api_server(role: Arc<Role>) -> String {
        fn answer(stream: &TcpStream, role: &Role) -> std::io::Result<()> {
            let mut reader = BufReader::new(stream);
            let (mut line, mut length) = (String::new(), 0);
            reader.read_line(&mut line)?;
            loop {
                let mut header = String::new();
                reader.read_line(&mut header)?;
                if header.trim().is_empty() {
                    break;
                }
                if let Some(size) = header.to_lowercase().strip_prefix("content-length:") {
                    length = size.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body)?;
            let body: Value = serde_json::from_slice(&body).unwrap_or_default();
            let address = line.split(' ').nth(1).unwrap_or_default();
            let path = address.split('?').next().unwrap_or_default();
            if address.contains("watch=true") {
                // No change ever comes.
                loop {
                    std::thread::park();
                }
            }
            let resource = |name: &str, kind: &str, namespaced: bool| json!({"name": name, "singularName": "", "namespaced": namespaced, "kind": kind, "verbs": ["get", "list", "watch"]});
            let list = |kind: &str, items: Vec<Value>| json!({"apiVersion": "v1", "kind": format!("{kind}List"), "metadata": {"resourceVersion": "1"}, "items": items});
            let object = |kind: &str, namespace: Option<&str>, name: &str| json!({"apiVersion": "v1", "kind": kind, "metadata": {"name": name, "namespace": namespace, "uid": name}});
            let version = json!({"groupVersion": "example.com/v1", "version": "v1"});
            let mut status = 200;
            let out = match path {
                _ if role.expired.load(Ordering::Relaxed) => {
                    status = 401;
                    json!({"kind": "Status", "apiVersion": "v1", "status": "Failure", "message": "Unauthorized", "reason": "Unauthorized", "code": 401})
                }
                "/version" => json!({"major": "1", "minor": "35", "gitVersion": "v1.35.0", "gitCommit": "", "gitTreeState": "", "buildDate": "", "goVersion": "", "compiler": "", "platform": ""}),
                "/api" => json!({"kind": "APIVersions", "versions": ["v1"], "serverAddressByClientCIDRs": []}),
                "/apis" => json!({"kind": "APIGroupList", "apiVersion": "v1", "groups": [{"name": "example.com", "versions": [version], "preferredVersion": version}]}),
                "/apis/example.com/v1" => json!({"kind": "APIResourceList", "groupVersion": "example.com/v1", "resources": [resource("widgets", "Widget", true)]}),
                "/apis/example.com/v1/namespaces/n2/widgets" => list("Widget", vec![object("Widget", Some("n2"), "gear")]),
                "/api/v1" => json!({"kind": "APIResourceList", "groupVersion": "v1", "resources": [resource("namespaces", "Namespace", false), resource("nodes", "Node", false), resource("pods", "Pod", true), resource("secrets", "Secret", true), resource("services", "Service", true)]}),
                "/api/v1/namespaces" => list("Namespace", (0..5).map(|n| object("Namespace", None, &format!("n{n}"))).collect()),
                "/api/v1/nodes" if role.granted.load(Ordering::Relaxed) => list("Node", vec![object("Node", None, "big")]),
                "/api/v1/services" => list("Service", vec![object("Service", Some("n0"), "web")]),
                "/api/v1/namespaces/n1/pods" => list("Pod", vec![object("Pod", Some("n1"), "one")]),
                "/api/v1/namespaces/n3/pods" => list("Pod", vec![object("Pod", Some("n3"), "three")]),
                _ if path.ends_with("selfsubjectrulesreviews") => {
                    let rule = |resource: &str| json!({"apiGroups": ["*"], "resources": [resource], "verbs": ["list"]});
                    let rules = match body.str("/spec/namespace") {
                        "n1" => vec![rule("services"), rule("pods")],
                        "n2" => vec![rule("services"), rule("widgets")],
                        _ => vec![rule("services")],
                    };
                    json!({"apiVersion": "authorization.k8s.io/v1", "kind": "SelfSubjectRulesReview", "spec": {}, "status": {"resourceRules": rules, "nonResourceRules": [], "incomplete": true}})
                }
                _ if path.ends_with("selfsubjectaccessreviews") => {
                    let of = |field| body.str(&format!("/spec/resourceAttributes/{field}"));
                    let (resource, namespace) = (of("resource"), of("namespace"));
                    while resource == "pods" && namespace == "n3" && !role.told.load(Ordering::Relaxed) {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    let allowed = of("verb") == "list" && (["services", "namespaces"].contains(&resource) || (resource, namespace) == ("pods", "n3") || resource == "nodes" && role.granted.load(Ordering::Relaxed));
                    json!({"apiVersion": "authorization.k8s.io/v1", "kind": "SelfSubjectAccessReview", "spec": {}, "status": {"allowed": allowed}})
                }
                _ => {
                    status = 403;
                    if path.ends_with("/secrets") {
                        role.refused.fetch_add(1, Ordering::Relaxed);
                    }
                    json!({"kind": "Status", "apiVersion": "v1", "status": "Failure", "message": format!("no {path}"), "reason": "Forbidden", "code": 403})
                }
            };
            let out = out.to_string();
            let mut stream = stream;
            write!(stream, "HTTP/1.1 {status} -\r\ncontent-type: application/json\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{out}", out.len())
        }
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let role = role.clone();
                // A client that is gone needs no answer.
                std::thread::spawn(move || _ = answer(&stream, &role));
            }
        });
        address
    }

    /// Waits for the network threads and for the pane.
    fn wait(pane: &Entity<ClusterPane>, cx: &mut TestAppContext, what: &str, is_done: impl Fn(&ClusterPane, &gpui_kit::App) -> bool) {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(20) {
            cx.run_until_parked();
            if cx.update(|cx| is_done(pane.read(cx), cx)) {
                return;
            }
            cx.update(|cx| pane.update(cx, |pane, _| pane.seen = Instant::now()));
            cx.executor().advance_clock(Duration::from_millis(100));
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("no {what}");
    }

    fn rows(pane: &ClusterPane, cx: &gpui_kit::App) -> Vec<String> {
        let mut rows: Vec<_> = pane.list.iter().filter_map(|list| list.read(cx).loaded_rows()).flatten().map(|row| row.name.to_string()).collect();
        rows.sort_unstable();
        rows
    }

    /// A pane that connects to the server. An empty `page` means that the user never opened this cluster.
    fn connected(profile: &std::path::Path, role: &Arc<Role>, page: &str, cx: &mut TestAppContext) -> (Entity<ClusterPane>, WindowHandle<gpui_kit::base::Root>) {
        // The answers come from the network threads.
        cx.executor().allow_parking();
        let server = api_server(role.clone());
        let path = profile.join("config");
        let config = json!({"apiVersion": "v1", "kind": "Config", "current-context": "test",
            "clusters": [{"name": "test", "cluster": {"server": server}}], "users": [{"name": "test", "user": {}}], "contexts": [{"name": "test", "context": {"cluster": "test", "user": "test"}}]});
        std::fs::write(&path, config.to_string()).unwrap();
        let entry = Entry { id: "test".into(), path, context: "test".into(), server };
        crate::store::test_window(profile, cx, |window, cx| {
            crate::store::store(cx).update(cx, |store, cx| store.change_view("test", cx, |view| view.last_page = page.into()));
            ClusterPane::new(entry, window, cx)
        })
    }

    #[gpui_kit::test]
    fn each_page_offers_its_own_namespaces(cx: &mut TestAppContext) {
        let profile = tempfile::tempdir().unwrap();
        let role = Arc::new(Role::default());
        let (pane, window) = connected(profile.path(), &role, "/Pod", cx);
        let names = |pane: &ClusterPane, cx: &gpui_kit::App| pane.namespaces.read(cx).all.clone();

        // The rules are enough for `n1`. Nobody told about `n3` yet, so it is hidden and the filter says that the check goes on.
        wait(&pane, cx, "pod of n1", |pane, cx| rows(pane, cx) == ["one"]);
        let list = cx.update(|cx| {
            let pane = pane.read(cx);
            assert_eq!(names(pane, cx), ["n1"]);
            assert!(pane.namespaces.read(cx).checked.is_some_and(|(checked, all)| checked < all && all == 5));
            pane.list.as_ref().unwrap().entity_id()
        });

        // The answer adds the namespace to the same list, so the search and the scroll stay.
        role.told.store(true, Ordering::Relaxed);
        wait(&pane, cx, "pod of n3", |pane, cx| rows(pane, cx) == ["one", "three"]);
        wait(&pane, cx, "end of the check", |pane, _| !pane.checks);
        cx.update(|cx| {
            let pane = pane.read(cx);
            assert_eq!((names(pane, cx), pane.namespaces.read(cx).checked), (vec!["n1".into(), "n3".into()], None));
            assert_eq!(pane.list.as_ref().unwrap().entity_id(), list);
        });

        // The charts say why they are empty.
        let feed = cx.update(|cx| {
            let Status::Ready(cluster) = &pane.read(cx).status else { panic!("not connected") };
            let cluster = cluster.clone();
            let source = pane.update(cx, |pane, cx| pane.source(&cluster, cx));
            cx.new(|_| Feed::new(source, Scope::Nodes, vec!["cpuUsage"]))
        });
        cx.update(|cx| feed.update(cx, |feed, cx| feed.tick(Range::default(), cx)));
        wait(&pane, cx, "reason", |_, cx| !feed.read(cx).waiting);
        cx.update(|cx| assert_eq!(feed.read(cx).error.as_deref(), Some("No Prometheus is in this cluster.")));

        // The services are everywhere.
        let open = |page: &'static str, cx: &mut TestAppContext| cx.update_window(window.into(), |_, window, cx| pane.update(cx, |pane, cx| pane.navigate(page.into(), window, cx))).unwrap();
        open("/Service", cx);
        wait(&pane, cx, "service", |pane, cx| rows(pane, cx) == ["web"]);
        cx.update(|cx| {
            assert_eq!(names(pane.read(cx), cx), ["n0", "n1", "n2", "n3", "n4"]);
        });
        // The columns of a custom resource come later than the page.
        open("example.com/Widget", cx);
        wait(&pane, cx, "widget", |pane, cx| rows(pane, cx) == ["gear"]);
        cx.update(|cx| {
            assert_eq!(names(pane.read(cx), cx), ["n2"]);
            pane.read(cx).namespaces.clone().update(cx, |filter, cx| filter.select(vec!["n0".into()], cx));
        });
        cx.run_until_parked();
        // The choice stays also on a page that does not allow it.
        open("/Pod", cx);
        wait(&pane, cx, "empty list", |pane, cx| rows(pane, cx).is_empty() && names(pane, cx) == ["n1", "n3"]);
        cx.update(|cx| assert_eq!(pane.read(cx).namespaces.read(cx).selected, ["n0"]));
        // The page says why, and the filter stays, so the user can choose another namespace.
        let reason = |pane: &ClusterPane, cx: &gpui_kit::App| pane.list.as_ref().and_then(|list| list.read(cx).denied()?.read(cx).details().map(str::to_owned));
        wait(&pane, cx, "reason of the list", |pane, cx| reason(pane, cx).as_deref() == Some("no /api/v1/namespaces/n0/pods"));
    }

    #[gpui_kit::test]
    fn a_page_that_the_role_refuses_says_so(cx: &mut TestAppContext) {
        let profile = tempfile::tempdir().unwrap();
        let role = Arc::new(Role::default());
        role.told.store(true, Ordering::Relaxed);
        let (pane, window) = connected(profile.path(), &role, "", cx);
        let open = |page: &'static str, cx: &mut TestAppContext| cx.update_window(window.into(), |_, window, cx| pane.update(cx, |pane, cx| pane.navigate(page.into(), window, cx))).unwrap();
        let reason = |pane: &ClusterPane, cx: &gpui_kit::App| pane.denied.as_ref().and_then(|denied| denied.read(cx).details().map(str::to_owned));

        // Nobody chose the page of the cluster, so a user without the nodes starts with the workloads.
        wait(&pane, cx, "workloads", |pane, _| pane.page == WORKLOADS && pane.overview.is_some());
        wait(&pane, cx, "end of the check", |pane, _| !pane.checks);

        // The items are there, and a click says why the page is empty.
        cx.update_window(window.into(), |_, window, cx| {
            window.render_frame(cx);
            assert!(window.find("/Node").visible());
            window.click(CLUSTER, cx);
        }).unwrap();
        wait(&pane, cx, "reason of the nodes", |pane, cx| pane.page == CLUSTER && reason(pane, cx).as_deref() == Some("no /api/v1/nodes"));
        cx.update_window(window.into(), |_, window, cx| {
            window.render_frame(cx);
            assert!(window.find_all("denied-text").is_empty());
            window.click("denied-details", cx);
            window.render_frame(cx);
            assert!(window.find("denied-text").visible());
        }).unwrap();

        // The cluster gives its reason once, also for another page that needs the same kind.
        open("/Secret", cx);
        wait(&pane, cx, "reason of the secrets", |pane, cx| reason(pane, cx).as_deref() == Some("no /api/v1/secrets"));
        for page in ["/Pod", "/Secret", RELEASES, "/Secret"] {
            open(page, cx);
            cx.update(|cx| assert_eq!(reason(pane.read(cx), cx).is_some(), page != "/Pod", "{page}"));
        }
        assert_eq!(role.refused.load(Ordering::Relaxed), 1);

        // After a new check the page opens.
        open("/Node", cx);
        role.granted.store(true, Ordering::Relaxed);
        cx.update_window(window.into(), |_, window, cx| pane.update(cx, |pane, cx| pane.reload(window, cx))).unwrap();
        wait(&pane, cx, "node", |pane, cx| pane.denied.is_none() && rows(pane, cx) == ["big"]);
        open("/Secret", cx);
        wait(&pane, cx, "second reason", |pane, cx| reason(pane, cx).is_some());
        assert_eq!(role.refused.load(Ordering::Relaxed), 2);
    }

    #[gpui_kit::test]
    fn a_refused_login_stands_in_place_of_the_page(cx: &mut TestAppContext) {
        let profile = tempfile::tempdir().unwrap();
        let role = Arc::new(Role::default());
        role.told.store(true, Ordering::Relaxed);
        let (pane, window) = connected(profile.path(), &role, "/Service", cx);
        wait(&pane, cx, "service", |pane, cx| rows(pane, cx) == ["web"] && !pane.checks);
        let list = cx.update(|cx| pane.read(cx).list.as_ref().unwrap().entity_id());
        let screen = |cx: &mut TestAppContext| {
            cx.update_window(window.into(), |_, window, cx| {
                window.render_frame(cx);
                (window.find_all("connection-error").len(), window.find_all(CLUSTER).len())
            }).unwrap()
        };
        assert_eq!(screen(cx), (0, 1));

        role.expired.store(true, Ordering::Relaxed);
        cx.update_window(window.into(), |_, window, cx| pane.update(cx, |pane, cx| pane.try_link(false, window, cx))).unwrap();
        wait(&pane, cx, "refused login", |pane, _| pane.trouble().is_some_and(|t| t.is_login) && pane.next_try().is_some());
        cx.update(|cx| {
            let pane = pane.read(cx);
            assert_eq!(pane.trouble().unwrap().error, "The API server answered 401: Unauthorized");
            assert!(pane.shows_trouble(cx));
        });
        assert_eq!(screen(cx), (1, 0));

        // The user logs in again. The same list goes on.
        role.expired.store(false, Ordering::Relaxed);
        cx.update_window(window.into(), |_, window, cx| window.click("reconnect", cx)).unwrap();
        wait(&pane, cx, "connection", |pane, cx| pane.trouble().is_none() && rows(pane, cx) == ["web"]);
        cx.update(|cx| assert_eq!(pane.read(cx).list.as_ref().unwrap().entity_id(), list));
        assert_eq!(screen(cx), (0, 1));
    }

    #[test]
    fn the_error_takes_the_page_when_the_connection_does_not_come_back() {
        let hides = |health: &Health| health.trouble.as_ref().is_some_and(|t| t.hides_page);
        let network = || Err(Error::Kube("no network".into()));
        // A lost network gets five tries.
        let mut health = Health::default();
        health.lose("lost".into());
        assert!(!hides(&health));
        let hidden: Vec<_> = (0..5).map(|_| { health.end(network()); hides(&health) }).collect();
        assert_eq!(hidden, [false, false, false, false, true]);
        health.end(Ok(()));
        assert!(!hides(&health));

        // A refused login gets one. Then the old page does not come back for another error or after a sleep.
        health.lose("401".into());
        assert!(!hides(&health));
        health.end(Err(Error::Login("401".into())));
        assert!(hides(&health));
        health.end(network());
        assert!(hides(&health));
        health.lose("The computer was asleep.".into());
        assert!(hides(&health));
        // The bar offers the new address.
        health.end(Err(Error::Moved("other".into())));
        assert!(!hides(&health));
    }

    #[test]
    fn tries_become_rare_and_the_start_of_the_loss_stays() {
        let mut health = Health::default();
        assert_eq!((health.left(true), health.left(false)), (10, 60));
        assert!(!health.end(Ok(())));
        health.lose("lost".into());
        health.trouble.as_mut().unwrap().since = 5;
        let waits: Vec<_> = (0..6)
            .map(|_| {
                assert!(health.end(Err(Error::Command("no".into()))));
                health.left(true)
            })
            .collect();
        assert_eq!(waits, [5, 10, 20, 30, 30, 30]);
        assert!(health.end(Err(Error::Moved("other".into()))));
        assert!(health.trouble.as_ref().is_some_and(|t| t.moved && t.since == 5));
        assert!(health.end(Ok(())) && health.trouble.is_none());
    }

    #[test]
    fn an_ended_forward_asks_for_one_check() {
        let mut health = Health::default();
        assert_eq!(health.next_step(|| false), Step::Report);
        assert_eq!(health.next_step(|| true), Step::Check);
        health.checking = true;
        assert_eq!(health.next_step(|| true), Step::Wait);
        // The connection works.
        health.end(Ok(()));
        assert_eq!(health.next_step(|| true), Step::Report);
        // The connection is lost: the next end needs a new check.
        assert_eq!(health.next_step(|| true), Step::Check);
        health.end(Err(Error::Command("no".into())));
        assert_eq!(health.next_step(|| true), Step::Wait);
        health.end(Ok(()));
        assert_eq!(health.next_step(|| true), Step::Check);
    }
}
