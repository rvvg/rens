//! What the overview pages and the node list count over many objects. A list for them keeps only the fields below.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use serde_json::Value;

use crate::format::{bytes_with, quantity};
use crate::json::{Json, seconds, text};
use crate::kinds::cells::{event_count, event_last_seen, event_object, has_issues, node_roles, pod_status, sidecars};
use crate::kinds::{Column, col, pod_claims};
use crate::model::{Cell, Meter, Row, Tone, shared};
use crate::metrics::Answer;
use crate::metrics::Usages;
use crate::items::{Item, Items};

pub struct Pod {
    uid: Arc<str>,
    pub namespace: Option<Arc<str>>,
    pub name: Arc<str>,
    /// Names of the persistent volume claims.
    pub claims: Box<[Arc<str>]>,
    node: Box<str>,
    status: Box<str>,
    /// Neither succeeded nor failed.
    active: bool,
    issues: bool,
    priority: i64,
    cpu: f64,
    memory: f64,
    /// Uids of the owner references.
    pub owners: Box<[Box<str>]>,
    labels: Box<[Box<str>]>,
}

/// The reason, the message and the time.
type Problem = (Box<str>, Box<str>, Option<i64>);

pub struct Node {
    uid: Arc<str>,
    pub name: Arc<str>,
    pub control_plane: bool,
    ready: bool,
    takes_workloads: bool,
    kubelet: Box<str>,
    os: Box<str>,
    platform: Box<str>,
    runtime: Box<str>,
    pods: f64,
    allocatable_pods: f64,
    /// Conditions that are a problem.
    problems: Box<[Problem]>,
}

/// An event of the type Warning.
pub struct Warning {
    uid: Arc<str>,
    namespace: Option<Arc<str>>,
    /// The same for all events of one object.
    object: Box<str>,
    /// The uid of the pod that the event is about.
    pod: Option<Box<str>>,
    last_seen: i64,
    row: Arc<Row>,
}

/// An object with pods, for the workloads overview.
pub struct Workload {
    uid: Arc<str>,
    namespace: Option<Arc<str>>,
    suspended: bool,
    /// Labels of the pods of a Deployment. The pods of the other kinds are found by their owner.
    labels: Option<Box<[Box<str>]>>,
}

macro_rules! item {
    ($type:ty, $namespace:expr) => {
        impl Item for $type {
            fn uid(&self) -> &Arc<str> {
                &self.uid
            }

            fn namespace(&self) -> Option<&Arc<str>> {
                let namespace: fn(&Self) -> Option<&Arc<str>> = $namespace;
                namespace(self)
            }
        }
    };
}
item!(Pod, |p| p.namespace.as_ref());
item!(Node, |_| None);
item!(Warning, |w| w.namespace.as_ref());
item!(Workload, |w| w.namespace.as_ref());

fn uid(object: &Value) -> Arc<str> {
    object.str("/metadata/uid").into()
}

fn namespace(object: &Value) -> Option<Arc<str>> {
    object.at("/metadata/namespace").as_str().map(Into::into)
}

fn boxed(texts: Vec<String>) -> Box<[Box<str>]> {
    texts.into_iter().map(Into::into).collect()
}

fn owners(object: &Value) -> Box<[Box<str>]> {
    object.list("/metadata/ownerReferences").iter().map(|o| o.str("/uid").into()).collect()
}

impl Pod {
    pub fn read(pod: &Value) -> Self {
        let request = |name| pod.list("/spec/containers").iter().chain(sidecars(pod)).filter_map(|c| quantity(&text(c.at("/resources/requests").get(name)?))).sum();
        Self {
            uid: uid(pod),
            namespace: namespace(pod),
            name: pod.str("/metadata/name").into(),
            claims: pod_claims(pod),
            node: pod.str("/spec/nodeName").into(),
            status: pod_status(pod).into(),
            active: !matches!(pod.str("/status/phase"), "Succeeded" | "Failed"),
            issues: has_issues(pod),
            priority: pod.int("/spec/priority"),
            cpu: request("cpu"),
            memory: request("memory"),
            owners: owners(pod),
            labels: boxed(pod.labels("/metadata/labels")),
        }
    }
}

impl Node {
    pub fn read(node: &Value) -> Self {
        let info = |name| node.str(&format!("/status/nodeInfo/{name}")).trim();
        let blocks = |t: &Value| {
            matches!(t.str("/key"), "node-role.kubernetes.io/control-plane" | "node-role.kubernetes.io/master") && matches!(t.str("/effect"), "NoSchedule" | "NoExecute")
        };
        let is_problem = |c: &&Value| match c.str("/type") {
            "Ready" => c.str("/status") != "True",
            "MemoryPressure" | "DiskPressure" | "PIDPressure" | "NetworkUnavailable" => c.str("/status") == "True",
            _ => false,
        };
        let conditions = node.list("/status/conditions");
        let (os, architecture) = (info("operatingSystem"), info("architecture"));
        let pods = |of: &str| quantity(&text(node.at(&format!("/status/{of}/pods")))).unwrap_or_default();
        Self {
            uid: uid(node),
            name: node.str("/metadata/name").into(),
            control_plane: node_roles(node).split(", ").any(|r| matches!(r, "master" | "control-plane")),
            ready: conditions.iter().any(|c| c.str("/type") == "Ready" && c.str("/status") == "True"),
            takes_workloads: !node.flag("/spec/unschedulable") && !node.list("/spec/taints").iter().any(blocks),
            kubelet: info("kubeletVersion").into(),
            os: info("osImage").into(),
            platform: if os.is_empty() || architecture.is_empty() { Box::default() } else { format!("{os}/{architecture}").into() },
            runtime: info("containerRuntimeVersion").into(),
            pods: pods("capacity"),
            allocatable_pods: pods("allocatable"),
            problems: conditions
                .iter()
                .filter(is_problem)
                .map(|c| {
                    let reason = if c.str("/reason").is_empty() { c.str("/type") } else { c.str("/reason") };
                    (reason.into(), c.str("/message").into(), seconds(c.str("/lastTransitionTime")))
                })
                .collect(),
        }
    }
}

impl Warning {
    pub fn read(event: &Value) -> Self {
        let object = event.at("/involvedObject");
        let (kind, name, object_uid) = (object.str("/kind"), object.str("/name"), object.str("/uid"));
        let last_seen = event_last_seen(event);
        let key = match kind {
            // The uid in the events of a node is often its name.
            "Node" => format!("Node/{name}"),
            _ if !object_uid.is_empty() => object_uid.into(),
            _ => format!("{kind}/{}/{name}", object.str("/namespace")),
        };
        let mut row = problem(&key, event.str("/reason"), event.str("/message").trim(), &format!("{kind}: {name}"), last_seen);
        row.cells[3] = Cell::int(event_count(event));
        row.cells[5] = Cell::Link(name.into(), Box::new(event_object(event)));
        Self {
            uid: uid(event),
            namespace: namespace(event),
            object: key.into(),
            pod: (kind == "Pod").then(|| object_uid.into()),
            last_seen: last_seen.unwrap_or_default(),
            row: Arc::new(row),
        }
    }
}

impl Workload {
    pub fn read(object: &Value) -> Self {
        Self {
            uid: uid(object),
            namespace: namespace(object),
            suspended: object.flag("/spec/suspend"),
            labels: None,
        }
    }

    pub fn read_deployment(object: &Value) -> Self {
        Self { labels: Some(boxed(object.labels("/spec/template/metadata/labels"))), ..Self::read(object) }
    }
}

/// The columns of the problems of a cluster. A row has one more cell at the end: a link to the object.
pub const ISSUES: &[Column] = &[
    col("reason", "Reason", 1.2),
    col("message", "Message", 3.).fixed_order(),
    col("object", "Involved Object", 1.5),
    col("count", "Count", 0.4).right(),
    col("last-seen", "Last Seen", 0.7),
];

fn problem(uid: &str, reason: &str, message: &str, object: &str, time: Option<i64>) -> Row {
    Row {
        uid: uid.into(),
        name: object.into(),
        namespace: None,
        cells: Box::new([
            Cell::Status(reason.into(), Tone::Error),
            Cell::text(if message.is_empty() { "<unknown>" } else { message }),
            Cell::text(object),
            Cell::Empty,
            time.map_or(Cell::Empty, Cell::Age),
            Cell::Empty,
        ]),
        labels: Box::default(),
        owners: Box::default(),
        claims: Box::default(),
        search: Box::default(),
    }
}

/// The newest warning of each object.
fn newest(warnings: &Items<Warning>) -> HashMap<&str, &Arc<Warning>> {
    let mut newest: HashMap<&str, &Arc<Warning>> = HashMap::new();
    for warning in warnings.iter() {
        let known = newest.entry(&warning.object).or_insert(warning);
        if (warning.last_seen, &warning.uid) > (known.last_seen, &known.uid) {
            *known = warning;
        }
    }
    newest
}

/// The text and the time of the newest warning of each pod, by the uid of the pod.
pub type PodWarnings = HashMap<Box<str>, (Arc<str>, i64)>;

pub fn pod_warnings(warnings: &Items<Warning>) -> PodWarnings {
    let text = |w: &Warning| [&w.row.cells[0], &w.row.cells[1]].map(Cell::plain).join(": ").into();
    newest(warnings).values().filter_map(|w| Some((w.pod.clone()?, (text(w), w.last_seen)))).collect()
}

/// Puts the newest warning into the cell of a pod with issues. A healthy pod has no such cell.
pub fn fill_warning(row: &mut Row, column: usize, warnings: &PodWarnings) {
    if let Some(Cell::Issue(issue)) = row.cells.get_mut(column) {
        issue.event = warnings.get(&*row.uid).cloned();
    }
}

/// Bad conditions of nodes, and the newest warning of each object. A healthy pod is not a problem any more.
pub fn issues(nodes: &Items<Node>, pods: &Items<Pod>, warnings: &Items<Warning>) -> Vec<Arc<Row>> {
    let of_nodes = nodes.iter().flat_map(|node| {
        node.problems.iter().map(|(reason, message, time)| {
            let mut row = problem(&format!("{}/{reason}", node.uid), reason, message, &format!("Node: {}", node.name), *time);
            row.cells[5] = Cell::Link(node.name.clone(), Box::new(crate::model::ObjectRef { api_version: "v1".into(), kind: "Node".into(), namespace: None, name: node.name.clone() }));
            Arc::new(row)
        })
    });
    let matters = |warning: &&&Arc<Warning>| match &warning.pod {
        None => true,
        // The two system priority classes start far above this number.
        Some(uid) => pods.get(uid).is_some_and(|pod| pod.issues || pod.priority >= 500_000),
    };
    of_nodes.chain(newest(warnings).values().filter(matters).map(|w| w.row.clone())).collect()
}

/// The facts about all nodes for the strip over the cluster overview.
#[derive(Debug, PartialEq, Default)]
pub struct Summary {
    pub ready: String,
    pub roles: String,
    pub kubelet: String,
    /// Why the versions of kubelet do not fit the version of the API server.
    pub skew: Vec<String>,
    pub os: String,
    pub platform: String,
    pub runtime: String,
}

/// The versions of kubelet that work with an API server are at most this many minors older.
const KUBELET_LAG: i64 = 3;

fn minor(version: &str) -> Option<(i64, i64)> {
    let mut parts = version.trim().trim_start_matches('v').split('.');
    let digits = |text: &str| text.chars().take_while(char::is_ascii_digit).collect::<String>().parse().ok();
    Some((parts.next()?.parse().ok()?, digits(parts.next()?)?))
}

pub fn summary(nodes: &Items<Node>, api_server: &str) -> Summary {
    let distinct = |field: fn(&Node) -> &str| {
        let mut counts = BTreeMap::<&str, usize>::new();
        for value in nodes.iter().map(|n| field(n)).filter(|v| !v.is_empty()) {
            *counts.entry(value).or_default() += 1;
        }
        let mut counts: Vec<_> = counts.into_iter().collect();
        counts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| crate::model::natural(a.0, b.0)));
        counts
    };
    let print = |values: Vec<(&str, usize)>| match values.as_slice() {
        [] => "unknown".into(),
        [(value, _)] => (*value).into(),
        many => many.iter().map(|(value, count)| format!("{value} ({count})")).collect::<Vec<_>>().join(", "),
    };
    let kubelets = distinct(|n| &n.kubelet);
    let skew = |(version, _): &(&str, usize)| {
        let ((major, own), (api_major, api)) = (minor(version)?, minor(api_server)?);
        let newer = (major, own) > (api_major, api);
        if newer {
            Some(format!("Kubelet {version} is newer than the API server ({api_server}). Kubernetes does not support this."))
        } else if major < api_major || api - own > KUBELET_LAG {
            Some(format!("Kubelet {version} is more than {KUBELET_LAG} minor versions older than the API server ({api_server}). Kubernetes does not support this."))
        } else {
            None
        }
    };
    let skew = kubelets.iter().filter_map(skew).collect();
    let count = |test: fn(&Node) -> bool| nodes.iter().filter(|n| test(n)).count();
    let (control, open) = (count(|n| n.control_plane), count(|n| n.control_plane && n.takes_workloads));
    let workers = nodes.len() - control;
    let mut roles = Vec::new();
    if control > 0 {
        roles.push(match open {
            0 => format!("{control} control plane"),
            _ if open == control => format!("{control} control plane (schedulable)"),
            _ => format!("{control} control plane ({open} schedulable)"),
        });
    }
    if workers > 0 {
        roles.push(format!("{workers} {}", if workers == 1 { "worker" } else { "workers" }));
    }
    Summary {
        ready: format!("{} / {}", count(|n| n.ready), nodes.len()),
        roles: if roles.is_empty() { "unknown".into() } else { roles.join(", ") },
        kubelet: print(kubelets),
        skew,
        os: print(distinct(|n| &n.os)),
        platform: print(distinct(|n| &n.platform)),
        runtime: print(distinct(|n| &n.runtime)),
    }
}

/// The names of the nodes to count, sorted, for `Scope::Cluster`. It is empty when all nodes have the same role.
pub fn nodes_of_role(nodes: &Items<Node>, control_plane: bool) -> Vec<String> {
    let mut names: Vec<_> = nodes.iter().filter(|n| n.control_plane == control_plane).map(|n| n.name.to_string()).collect();
    if names.len() == nodes.len() {
        names.clear();
    }
    names.sort_unstable();
    names
}

/// The capacity and the allocatable number of pods of the nodes with this role, or of all when no node has it.
pub fn pod_capacity(nodes: &Items<Node>, control_plane: bool) -> (f64, f64) {
    let any = nodes.iter().any(|n| n.control_plane == control_plane);
    let some = nodes.iter().filter(|n| !any || n.control_plane == control_plane);
    some.fold((0., 0.), |sum, n| (sum.0 + n.pods, sum.1 + n.allocatable_pods))
}

/// The names of the pods of each claim, by its namespace and its name.
pub type ClaimPods = HashMap<(Option<Arc<str>>, Arc<str>), String>;

pub fn claim_pods(pods: &Items<Pod>) -> ClaimPods {
    let mut names = HashMap::<_, Vec<_>>::new();
    for pod in pods.iter() {
        for claim in &pod.claims {
            names.entry((pod.namespace.clone(), claim.clone())).or_default().push(pod.name.clone());
        }
    }
    let join = |mut pods: Vec<Arc<str>>| {
        pods.sort_unstable();
        pods.join(", ")
    };
    names.into_iter().map(|(claim, pods)| (claim, join(pods))).collect()
}

/// The lists behind the cluster overview.
#[derive(Default)]
pub struct ClusterLists {
    pub nodes: Items<Node>,
    pub pods: Items<Pod>,
    pub warnings: Items<Warning>,
}

/// The nodes with one role.
#[derive(Default)]
pub struct RoleFacts {
    pub exists: bool,
    /// See `nodes_of_role`.
    pub names: Vec<String>,
    /// See `pod_capacity`.
    pub pods: (f64, f64),
}

/// What the cluster overview shows of its lists.
#[derive(Default)]
pub struct ClusterFacts {
    pub summary: Summary,
    /// The nodes and the warnings are loaded.
    pub is_ready: bool,
    pub nodes: usize,
    pub control_plane: RoleFacts,
    pub workers: RoleFacts,
    /// `None` while one of the lists loads.
    pub issues: Option<Vec<Arc<Row>>>,
    pub error: Option<String>,
}

impl ClusterFacts {
    pub fn of(lists: &ClusterLists, api_server: &str) -> Self {
        let ClusterLists { nodes, pods, warnings } = lists;
        let role = |control_plane| RoleFacts {
            exists: nodes.iter().any(|n| n.control_plane == control_plane),
            names: nodes_of_role(nodes, control_plane),
            pods: pod_capacity(nodes, control_plane),
        };
        let is_ready = nodes.is_loaded() && warnings.is_loaded();
        Self {
            summary: summary(nodes, api_server),
            is_ready,
            nodes: nodes.len(),
            control_plane: role(true),
            workers: role(false),
            issues: (is_ready && pods.is_loaded()).then(|| issues(nodes, pods, warnings)),
            error: nodes.error().or_else(|| pods.error()).or_else(|| warnings.error()),
        }
    }
}

/// The kinds of the workloads overview after the pods: group, kind, title, and the status of an object without a pod.
pub const WORKLOADS: [(&str, &str, &str, &str); 6] = [
    ("apps", "Deployment", "Deployments", "Running"),
    ("apps", "DaemonSet", "Daemon Sets", "Running"),
    ("apps", "StatefulSet", "Stateful Sets", "Running"),
    ("apps", "ReplicaSet", "Replica Sets", "Running"),
    ("batch", "Job", "Jobs", "Succeeded"),
    ("batch", "CronJob", "Cron Jobs", ""),
];

/// The lists behind the workloads overview.
#[derive(Default)]
pub struct WorkloadLists {
    pub pods: Items<Pod>,
    /// In the order of `WORKLOADS`.
    pub workloads: [Items<Workload>; 6],
}

/// One kind of the workloads overview.
pub struct Count {
    pub api_version: &'static str,
    pub kind: &'static str,
    pub title: &'static str,
    pub total: usize,
    pub is_loaded: bool,
    pub statuses: Vec<StatusCount>,
}

/// The counts of all kinds, and why some of them are not complete.
pub fn counts(lists: &WorkloadLists) -> (Vec<Count>, Vec<String>) {
    let WorkloadLists { pods, workloads } = lists;
    let mut out = vec![Count { api_version: "v1", kind: "Pod", title: "Pods", total: pods.len(), is_loaded: pods.is_loaded(), statuses: pod_statuses(pods) }];
    out.extend(WORKLOADS.into_iter().zip(workloads).map(|((group, kind, title, idle), list)| {
        let statuses = if kind == "CronJob" { cron_job_statuses(list) } else { workload_statuses(list, pods, idle) };
        Count { api_version: if group == "apps" { "apps/v1" } else { "batch/v1" }, kind, title, total: list.len(), is_loaded: list.is_loaded(), statuses }
    }));
    (out, workloads.iter().map(Items::error).chain([pods.error()]).flatten().collect())
}

/// How a status counts for the health of a workload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Health {
    Good,
    Neutral,
    Bad,
}

/// The statuses that the workloads overview shows, in its order.
const STATUSES: [(&str, Tone, Health); 12] = [
    ("Running", Tone::Ok, Health::Good),
    ("Scheduled", Tone::Ok, Health::Good),
    ("Succeeded", Tone::Success, Health::Good),
    ("Complete", Tone::Success, Health::Good),
    ("Pending", Tone::Warning, Health::Neutral),
    ("Suspended", Tone::Warning, Health::Neutral),
    ("Terminating", Tone::Terminated, Health::Neutral),
    ("Finalizing", Tone::Terminated, Health::Neutral),
    ("Terminated", Tone::Terminated, Health::Neutral),
    ("Unknown", Tone::Vague, Health::Neutral),
    ("Failed", Tone::Error, Health::Bad),
    ("Evicted", Tone::Error, Health::Bad),
];

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StatusCount {
    pub label: &'static str,
    pub tone: Tone,
    pub health: Health,
    pub count: usize,
}

fn count<'a>(statuses: impl Iterator<Item = &'a str>) -> Vec<StatusCount> {
    let mut counts = [0; STATUSES.len()];
    for status in statuses {
        if let Some(n) = STATUSES.iter().zip(&mut counts).find(|((label, ..), _)| label.eq_ignore_ascii_case(status)).map(|(_, n)| n) {
            *n += 1;
        }
    }
    STATUSES.iter().zip(counts).filter(|(_, n)| *n > 0).map(|((label, tone, health), count)| StatusCount { label, tone: *tone, health: *health, count }).collect()
}

pub fn pod_statuses(pods: &Items<Pod>) -> Vec<StatusCount> {
    count(pods.iter().map(|p| &*p.status))
}

pub fn cron_job_statuses(jobs: &Items<Workload>) -> Vec<StatusCount> {
    count(jobs.iter().map(|j| if j.suspended { "Suspended" } else { "Scheduled" }))
}

/// The status of a workload comes from its pods. `idle` is the status of one without a pod that failed, waits or runs.
pub fn workload_statuses(workloads: &Items<Workload>, pods: &Items<Pod>, idle: &'static str) -> Vec<StatusCount> {
    type Key<'a> = (Option<&'a str>, &'a str);
    // One label of a Deployment finds a few pods, and the other labels then filter them.
    let (mut by_owner, mut by_label) = (HashMap::<Key, Vec<&Pod>>::new(), HashMap::<Key, Vec<&Pod>>::new());
    let with_labels = workloads.iter().any(|w| w.labels.is_some());
    for pod in pods.iter() {
        for owner in &pod.owners {
            by_owner.entry((None, owner)).or_default().push(pod);
        }
        for label in pod.labels.iter().filter(|_| with_labels) {
            by_label.entry((pod.namespace.as_deref(), label)).or_default().push(pod);
        }
    }
    let status = |workload: &Arc<Workload>| {
        let found = match &workload.labels {
            None => by_owner.get(&(None, &*workload.uid)),
            Some(labels) => labels.iter().map(|l| by_label.get(&(workload.namespace.as_deref(), l))).min_by_key(|p| p.map_or(0, Vec::len)).flatten(),
        };
        let own = |pod: &&&Pod| workload.labels.iter().flatten().all(|l| pod.labels.contains(l));
        let has = |status: &str| found.into_iter().flatten().filter(own).any(|p| *p.status == *status);
        ["Failed", "Pending", "Running"].into_iter().find(|s| has(s)).unwrap_or(idle)
    };
    count(workloads.iter().map(status))
}

/// What the pods of a node ask for.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Requests {
    pub pods: usize,
    pub cpu: f64,
    pub memory: f64,
}

pub fn requests(pods: &Items<Pod>) -> HashMap<Box<str>, Requests> {
    let mut all = HashMap::<_, Requests>::new();
    for pod in pods.iter().filter(|p| p.active && !p.node.is_empty()) {
        let sum = all.entry(pod.node.clone()).or_default();
        (sum.pods, sum.cpu, sum.memory) = (sum.pods + 1, sum.cpu + pod.cpu, sum.memory + pod.memory);
    }
    all
}

fn cores(value: f64) -> String {
    if value < 10. { format!("{value:.2}") } else { format!("{value:.1}") }
}

fn short_bytes(value: f64) -> String {
    if value < 1024. { format!("{:.1}Ki", value / 1024.) } else { bytes_with(value, 1).trim_end_matches('B').into() }
}

/// Fills the four columns of a node with numbers. The numbers of metrics-server are newer than those of Prometheus.
pub fn fill_node(row: &mut Row, usages: &Usages, metrics: &Answer, requests: Option<&HashMap<Box<str>, Requests>>) {
    let name = row.name.clone();
    let metric = |query: &str| {
        let is_own = |s: &&crate::metrics::Series| ["node", "instance", "kubernetes_node"].iter().any(|l| s.labels.get(*l).is_some_and(|v| **v == *name));
        metrics.get(query)?.iter().find(is_own)?.points.last().map(|(_, v)| *v)
    };
    let own = requests.map(|all| all.get(&*name).copied().unwrap_or_default());
    let now = usages.get(&(None, name.clone()));
    let resource = |allocatable: f64, used: Option<f64>, total: Option<f64>, now: Option<f64>, asked: Option<f64>, print: &dyn Fn(f64) -> String, exact: &dyn Fn(f64) -> String| {
        let total = total.filter(|t| *t > 0.);
        let (used, max) = if total.is_some() { (used, total.unwrap_or_default()) } else { (now, allocatable) };
        let shown = now.or(used).map_or("N/A".into(), print);
        let mut tip = Vec::new();
        if let Some(used) = used.filter(|_| max > 0.) {
            tip.push(format!("Usage: {:.2}% of {}", used * 100. / max, exact(max)));
        }
        if let Some(asked) = asked {
            let share = if allocatable > 0. { format!(" ({:.0}% of allocatable {})", asked * 100. / allocatable, exact(allocatable)) } else { String::new() };
            tip.push(format!("Requests: {}{share}", exact(asked)));
        }
        Meter { allocatable, used, asked, max, text: asked.map_or(shown.clone(), |a| format!("{shown} / {}", print(a))).into(), tip: tip.join("\n").into() }
    };
    let exact_cores = |v| format!("{} cores", cores(v));
    let exact_bytes = |v| bytes_with(v, 3);
    for (ix, cell) in row.cells.iter_mut().enumerate().skip(1).take(4) {
        let allocatable = if let Cell::Meter(meter) = cell { meter.allocatable } else { continue };
        let meter = match ix {
            1 => resource(allocatable, metric("cpuUsage"), metric("cpuCapacity"), now.map(|u| u.cpu), own.map(|r| r.cpu), &cores, &exact_cores),
            2 => resource(allocatable, metric("workloadMemoryUsage"), metric("memoryAllocatableCapacity"), now.map(|u| u.memory), own.map(|r| r.memory), &short_bytes, &exact_bytes),
            3 => match (metric("fsUsage"), metric("fsSize").filter(|s| *s > 0.)) {
                (Some(used), Some(size)) => Meter {
                    allocatable,
                    used: Some(used),
                    asked: None,
                    max: size,
                    text: format!("{} / {}", short_bytes(used), short_bytes(size)).into(),
                    tip: format!("Usage: {:.2}% of {}", used * 100. / size, bytes_with(size, 3)).into(),
                },
                _ => Meter { allocatable, ..Meter::default() },
            },
            _ => match own {
                Some(own) => {
                    let pods = own.pods as f64;
                    let (text, tip) = if allocatable > 0. {
                        (format!("{pods} / {allocatable}"), format!("{pods} of {allocatable} allocatable pods ({:.0}%)", pods * 100. / allocatable))
                    } else {
                        (pods.to_string(), String::new())
                    };
                    Meter { allocatable, used: Some(pods), asked: None, max: allocatable, text: text.into(), tip: tip.into() }
                }
                None => Meter { allocatable, ..Meter::default() },
            },
        };
        *cell = Cell::Meter(Box::new(meter));
    }
}

/// The used and all bytes of the volume of each claim. The key is `namespace/name`.
pub type ClaimUsage = HashMap<String, (f64, f64)>;

pub fn claim_usage(metrics: &Answer) -> ClaimUsage {
    let read = |query: &str| {
        let key = |s: &crate::metrics::Series| Some((format!("{}/{}", s.labels.get("namespace")?, s.labels.get("persistentvolumeclaim")?), s.points.last()?.1));
        metrics.get(query).into_iter().flatten().filter_map(key).collect::<HashMap<_, _>>()
    };
    let sizes = read("diskCapacity");
    read("diskUsage").into_iter().filter_map(|(claim, used)| Some((sizes.get(&claim).copied().filter(|size| *size > 0.)?, claim, used))).map(|(size, claim, used)| (claim, (used, size))).collect()
}

/// Fills the usage of a claim, or of a volume with its claim in the column `claim`.
/// The metrics know only the claim, so a volume that lost its claim has no number.
pub fn fill_volume(row: &mut Row, [usage, status]: [usize; 2], claim: Option<usize>, claims: &ClaimUsage) {
    let is_bound = row.cells.get(status).is_some_and(|s| s.plain() == "Bound");
    let of_claim = match claim.map(|ix| row.cells.get(ix)) {
        Some(Some(Cell::Link(name, target))) => Some((&target.namespace, name)),
        Some(_) => None,
        None => Some((&row.namespace, &row.name)),
    };
    let found = of_claim.filter(|_| is_bound).and_then(|(namespace, name)| claims.get(&format!("{}/{name}", namespace.as_deref().unwrap_or_default())));
    let meter = found.map(|(used, size)| {
        let share = used * 100. / size;
        // The list sorts by `used`, so it is the share and not the bytes.
        Meter { used: Some(share), max: 100., text: format!("{share:.1}%").into(), tip: format!("Usage: {} of {}", bytes_with(*used, 3), bytes_with(*size, 3)).into(), ..Meter::default() }
    });
    if let Some(cell) = row.cells.get_mut(usage) {
        *cell = Cell::Meter(Box::new(meter.unwrap_or_default()));
    }
}

/// Fills the columns CPU and Memory of a pod.
pub fn fill_pod(row: &mut Row, cpu: usize, memory: usize, usages: &Usages) {
    let usage = usages.get(&(row.namespace.clone(), row.name.clone()));
    let number = |value: Option<f64>, print: fn(f64) -> String| match value {
        Some(value) => Cell::Number(value, print(value).into()),
        // It sorts before the pods that use nothing.
        None => Cell::Number(-1., shared("N/A")),
    };
    for (ix, cell) in [(cpu, number(usage.map(|u| u.cpu), |v| format!("{v:.3}"))), (memory, number(usage.map(|u| u.memory), crate::format::bytes))] {
        if let Some(place) = row.cells.get_mut(ix) {
            *place = cell;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metrics::Series;
    use crate::metrics::Usage;
    use crate::items::Update;
    use serde_json::json;

    fn items<T: Item>(objects: &[Value], read: fn(&Value) -> T) -> Items<T> {
        let mut items = Items::default();
        items.apply(Update::Reset(None, objects.iter().map(|o| Arc::new(read(o))).collect())).unwrap();
        items
    }

    fn pod(uid: &str, phase: &str, owner: &str, label: &str) -> Value {
        json!({
            "metadata": {"uid": uid, "name": uid, "namespace": "a", "ownerReferences": [{"uid": owner}], "labels": {"app": label, "x": "y"}},
            "spec": {"nodeName": "n1", "containers": [{"name": "c", "resources": {"requests": {"cpu": "250m", "memory": "1Mi"}}}, {"name": "d"}]},
            "status": {"phase": phase, "conditions": [{"type": "Ready", "status": if phase == "Running" { "True" } else { "False" }}]},
        })
    }

    fn node(name: &str, role: &str, version: &str) -> Value {
        json!({
            "metadata": {"uid": name, "name": name, "labels": {format!("node-role.kubernetes.io/{role}"): ""}},
            "status": {
                "nodeInfo": {"kubeletVersion": version, "osImage": "Debian", "operatingSystem": "linux", "architecture": "arm64"},
                "capacity": {"pods": "110"}, "allocatable": {"pods": "100", "cpu": "2", "memory": "4Gi"},
                "conditions": [{"type": "Ready", "status": "True"}, {"type": "DiskPressure", "status": "True", "reason": "Full", "message": "m"}, {"type": "EtcdIsVoter", "status": "True"}],
            },
        })
    }

    #[test]
    fn a_sidecar_counts_like_a_container() {
        let mut object = pod("p1", "Running", "rs1", "web");
        object["spec"]["initContainers"] = json!([
            {"name": "proxy", "restartPolicy": "Always", "resources": {"requests": {"cpu": "100m", "memory": "2Mi"}}},
            {"name": "setup", "resources": {"requests": {"cpu": "5", "memory": "1Gi"}}},
        ]);
        let read = Pod::read(&object);
        assert_eq!((read.cpu, read.memory), (0.35, 3. * 1024. * 1024.));
    }

    #[test]
    fn the_name_of_a_pod() {
        let mut object = pod("p1", "Running", "rs1", "web");
        object["spec"]["volumes"] = json!([{"persistentVolumeClaim": {"claimName": "data"}}, {"emptyDir": {}}]);
        let pod = Pod::read(&object);
        assert_eq!((&**pod.uid(), pod.namespace().map(|n| &**n), &*pod.name), ("p1", Some("a"), "p1"));
        assert_eq!((&*pod.owners, &*pod.claims), (&["rs1".into()][..], &["data".into()][..]));
        let pod = Pod::read(&json!({"metadata": 5, "spec": "x"}));
        assert!(pod.name.is_empty() && pod.namespace.is_none() && pod.owners.is_empty() && pod.claims.is_empty());
    }

    #[test]
    fn statuses_of_workloads() {
        let mut other = pod("p5", "Failed", "none", "web");
        other["metadata"]["namespace"] = json!("b");
        let pods = items(&[pod("p1", "Running", "rs1", "web"), pod("p2", "Pending", "rs1", "web"), pod("p3", "Failed", "rs2", "db"), pod("p4", "CrashLoopBackOff", "x", "z"), other], Pod::read);
        let show = |all: Vec<StatusCount>| all.iter().map(|s| format!("{} {}", s.label, s.count)).collect::<Vec<_>>().join(", ");
        // The unknown phase is in no group.
        assert_eq!(show(pod_statuses(&pods)), "Running 1, Pending 1, Failed 2");
        let sets = items(&["rs1", "rs2", "rs3"].map(|u| json!({"metadata": {"uid": u, "namespace": "a"}})), Workload::read);
        assert_eq!(show(workload_statuses(&sets, &pods, "Running")), "Running 1, Pending 1, Failed 1");
        assert_eq!(show(workload_statuses(&sets, &pods, "Succeeded")), "Succeeded 1, Pending 1, Failed 1");
        let deployment = |labels: Value| json!({"metadata": {"uid": labels.to_string(), "namespace": "a"}, "spec": {"template": {"metadata": {"labels": labels}}}});
        let deployments = items(&[deployment(json!({"app": "web", "x": "y"})), deployment(json!({"app": "db", "x": "no"})), deployment(json!({}))], Workload::read_deployment);
        // The failed pod with the same label is in another namespace.
        assert_eq!(show(workload_statuses(&deployments, &pods, "Running")), "Running 2, Pending 1");
        let jobs = items(&[json!({"metadata": {"uid": "1"}, "spec": {"suspend": true}}), json!({"metadata": {"uid": "2"}})], Workload::read);
        assert_eq!(show(cron_job_statuses(&jobs)), "Scheduled 1, Suspended 1");
    }

    #[test]
    fn issues_of_a_cluster() {
        let event = |uid: &str, kind: &str, object: &str, time: &str| {
            json!({"metadata": {"uid": uid, "namespace": "a"}, "type": "Warning", "reason": uid, "message": "m", "lastTimestamp": time,
                "involvedObject": {"kind": kind, "name": object, "namespace": "a", "uid": if kind == "Pod" { object } else { "" }}})
        };
        let mut system = pod("p3", "Running", "", "");
        system["spec"]["priority"] = json!(2_000_000_000);
        let pods = items(&[pod("p1", "Running", "", ""), pod("p2", "Pending", "", ""), system], Pod::read);
        let (old, new) = ("2026-01-01T00:00:00Z", "2026-01-02T00:00:00Z");
        let warnings = items(
            &[
                event("healthy", "Pod", "p1", new),
                event("gone", "Pod", "p9", new),
                event("older", "Pod", "p2", old),
                event("waits", "Pod", "p2", new),
                event("system", "Pod", "p3", old),
                event("job", "Job", "j", old),
            ],
            Warning::read,
        );
        let mut found: Vec<_> = issues(&items(&[node("n1", "worker", "v1.30.0")], Node::read), &pods, &warnings).iter().map(|r| r.cells[0].plain()).collect();
        found.sort_unstable();
        assert_eq!(found, ["Full", "job", "system", "waits"]);

        let kind = crate::kinds::KINDS.iter().find(|k| k.api.kind == "Pod").unwrap();
        let (column, texts) = (kind.column("warning").unwrap(), pod_warnings(&warnings));
        let mut row = kind.row(&pod("p2", "Pending", "", ""));
        fill_warning(&mut row, column, &texts);
        assert_eq!(row.cells[column].plain(), "waits: m");
        // The event is deleted.
        fill_warning(&mut row, column, &HashMap::new());
        assert_eq!(row.cells[column].plain(), "The pod is not ready: Pending");
        let mut row = kind.row(&pod("p1", "Succeeded", "", ""));
        fill_warning(&mut row, column, &texts);
        assert_eq!(row.cells[column], Cell::Empty);
    }

    #[test]
    fn a_page_waits_for_its_lists() {
        let mut lists = ClusterLists { nodes: items(&[node("n1", "worker", "v1.30.0")], Node::read), ..Default::default() };
        assert!(!ClusterFacts::of(&lists, "v1.30.0").is_ready);
        // A list that the cluster refuses is not waited for.
        _ = lists.warnings.apply(Update::Failed(None, "no events".into(), true));
        let facts = ClusterFacts::of(&lists, "v1.30.0");
        assert!(facts.is_ready && facts.issues.is_none() && facts.workers.exists && !facts.control_plane.exists);
        assert_eq!((facts.nodes, facts.error.as_deref()), (1, Some("no events")));
        let mut bound = pod("p1", "Running", "", "");
        bound["spec"]["volumes"] = json!([{"persistentVolumeClaim": {"claimName": "data"}}]);
        let mut second = bound.clone();
        (second["metadata"]["uid"], second["metadata"]["name"]) = (json!("p0"), json!("p0"));
        lists.pods = items(&[bound, second], Pod::read);
        assert_eq!(ClusterFacts::of(&lists, "v1.30.0").issues.unwrap().len(), 1);
        assert_eq!(claim_pods(&lists.pods), HashMap::from([((Some("a".into()), "data".into()), "p0, p1".to_owned())]));

        let mut lists = WorkloadLists { pods: lists.pods, ..Default::default() };
        _ = lists.workloads[5].apply(Update::Failed(None, "no jobs".into(), true));
        let (all, errors) = counts(&lists);
        assert_eq!(all.iter().map(|c| c.is_loaded).collect::<Vec<_>>(), [true, false, false, false, false, false, true]);
        assert_eq!((all[0].total, errors), (2, vec!["no jobs".to_owned()]));
    }

    #[test]
    fn summary_of_nodes() {
        let nodes = items(&[node("n1", "control-plane", "v1.31.0"), node("n2", "worker", "v1.26.9"), node("n3", "worker", "v1.31.0")], Node::read);
        let s = summary(&nodes, "v1.30.2");
        assert_eq!((&*s.ready, &*s.roles), ("3 / 3", "1 control plane (schedulable), 2 workers"));
        assert_eq!((&*s.kubelet, &*s.os, &*s.platform, &*s.runtime), ("v1.31.0 (2), v1.26.9 (1)", "Debian", "linux/arm64", "unknown"));
        assert_eq!(s.skew.len(), 2);
        assert!(summary(&nodes, "").skew.is_empty());
        assert_eq!(nodes_of_role(&nodes, false), ["n2", "n3"]);
        assert_eq!(pod_capacity(&nodes, true), (110., 100.));
        let one = items(&[node("n1", "control-plane", "v1")], Node::read);
        assert!(nodes_of_role(&one, true).is_empty() && nodes_of_role(&one, false).is_empty());
        assert_eq!(pod_capacity(&one, false), (110., 100.));
    }

    #[test]
    fn the_usage_of_a_volume() {
        let kind = crate::kinds::find("", "PersistentVolume").unwrap();
        let [usage, claim_column, status] = ["usage", "claim", "status"].map(|id| kind.column(id).unwrap());
        let volume = |claim: &str, phase: &str| kind.row(&json!({"metadata": {"name": "v", "uid": claim}, "spec": {"claimRef": {"namespace": "a", "name": claim}}, "status": {"phase": phase}}));
        let series = |claim: &str, value| Series { labels: BTreeMap::from([("namespace".to_owned(), "a".to_owned()), ("persistentvolumeclaim".to_owned(), claim.to_owned())]), points: vec![(0, 1.), (60, value)] };
        let claims = claim_usage(&Answer::from([
            ("diskUsage", vec![series("small", 512.), series("big", 2048.), series("empty", 0.), series("no-size", 1.)]),
            ("diskCapacity", vec![series("small", 1024.), series("big", 8192.), series("empty", 0.)]),
        ]));
        let cell = |claim: &str, phase: &str| {
            let mut row = volume(claim, phase);
            fill_volume(&mut row, [usage, status], Some(claim_column), &claims);
            row.cells[usage].clone()
        };
        assert_eq!((cell("small", "Bound").plain(), cell("big", "Bound").plain()), ("50.0%".into(), "25.0%".into()));
        // The order is that of the share and not that of the bytes.
        assert!(cell("small", "Bound").compare(&cell("big", "Bound")).is_gt());
        // Another volume can have the claim now.
        for (claim, phase) in [("small", "Released"), ("empty", "Bound"), ("no-size", "Bound"), ("other", "Bound")] {
            assert_eq!(cell(claim, phase), Cell::Meter(Box::default()), "{claim} {phase}");
        }
        // The claim has the same number as its volume.
        let kind = crate::kinds::find("", "PersistentVolumeClaim").unwrap();
        let [usage, status] = ["usage", "status"].map(|id| kind.column(id).unwrap());
        let of = |namespace: &str| {
            let mut row = kind.row(&json!({"metadata": {"name": "small", "namespace": namespace, "uid": "c"}, "status": {"phase": "Bound"}}));
            fill_volume(&mut row, [usage, status], None, &claims);
            row.cells[usage].clone()
        };
        assert_eq!((of("a"), of("b")), (cell("small", "Bound"), Cell::Meter(Box::default())));
    }

    #[test]
    fn cells_of_nodes_and_pods() {
        let kind = crate::kinds::find("", "Node").unwrap();
        let mut row = kind.row(&node("n1", "worker", "v1"));
        let asked = requests(&items(&[pod("p1", "Running", "", ""), pod("p2", "Succeeded", "", "")], Pod::read));
        assert_eq!(asked["n1"], Requests { pods: 1, cpu: 0.25, memory: 1048576. });
        let texts = |row: &Row| row.cells[1..5].iter().map(Cell::plain).collect::<Vec<_>>();
        fill_node(&mut row, &Usages::new(), &Answer::new(), None);
        assert_eq!(texts(&row), ["N/A", "N/A", "", ""]);
        let usages = Usages::from([((None, "n1".into()), Usage { cpu: 0.5, memory: 1073741824. })]);
        let series = |value| vec![Series { labels: BTreeMap::from([("instance".to_owned(), "n1".to_owned())]), points: vec![(0, value)] }];
        let metrics = Answer::from([("fsUsage", series(512.)), ("fsSize", series(2048.)), ("cpuUsage", series(1.)), ("cpuCapacity", series(4.))]);
        fill_node(&mut row, &usages, &metrics, Some(&asked));
        assert_eq!(texts(&row), ["0.50 / 0.25", "1.0Gi / 1.0Mi", "0.5Ki / 2.0Ki", "1 / 100"]);
        let Cell::Meter(cpu) = &row.cells[1] else { panic!() };
        assert_eq!((cpu.used, cpu.max, cpu.allocatable), (Some(1.), 4., 2.));

        let kind = crate::kinds::find("", "Pod").unwrap();
        let mut row = kind.row(&pod("p1", "Running", "", ""));
        let (cpu, memory) = (kind.column("cpuUsage").unwrap(), kind.column("memoryUsage").unwrap());
        fill_pod(&mut row, cpu, memory, &Usages::from([((Some("a".into()), "p1".into()), Usage { cpu: 0.0123, memory: 2048. })]));
        assert_eq!((row.cells[cpu].plain(), row.cells[memory].plain()), ("0.012".into(), "2.0KiB".into()));
        fill_pod(&mut row, cpu, memory, &Usages::new());
        assert_eq!(row.cells[cpu].plain(), "N/A");
    }
}
