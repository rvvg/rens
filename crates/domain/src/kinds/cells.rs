//! Makes the cells of a row. Each function returns the cells of its columns in order,
//! without the name, namespace and age, which are the same in all kinds.

use std::sync::Arc;

use serde_json::Value;

use super::{Kind, preferred_version};
use crate::format;
use crate::json::{Json, seconds, text};
use crate::model::{Brick, Cell, Issue, Meter, ObjectRef, Tone, shared};

type Cells = Vec<Cell>;

fn num(value: i64) -> Cell {
    Cell::int(value)
}

pub(crate) fn status(text: &str, tones: &[(&str, Tone)]) -> Cell {
    let tone = tones.iter().find(|(name, _)| *name == text).map_or(Tone::Plain, |(_, tone)| *tone);
    Cell::Status(shared(text), tone)
}

pub(crate) fn link(api_version: &str, kind: &str, namespace: Option<&str>, name: &str) -> Cell {
    if name.is_empty() {
        return Cell::Empty;
    }
    let namespace = namespace.filter(|n| !n.is_empty()).map(Into::into);
    let name: Arc<str> = name.into();
    Cell::Link(name.clone(), Box::new(ObjectRef { api_version: shared(api_version), kind: shared(kind), namespace, name }))
}

pub fn none(_: &Value) -> Cells {
    Vec::new()
}

/// The state of a custom resource whose CRD the user may not read. Most of them have one of these two fields.
pub(crate) fn unknown(object: &Value) -> Cells {
    let ready = || object.list("/status/conditions").iter().find(|c| c.str("/type") == "Ready");
    let text = match (object.str("/status/phase"), ready().map(|c| c.str("/status"))) {
        ("", Some("True")) => "Ready",
        ("", Some(_)) => "Not ready",
        (phase, _) => phase,
    };
    vec![Cell::text(text)]
}

/// The colour of the text of a pod status.
pub(crate) const POD_STATUS: &[(&str, Tone)] = &[
    ("Running", Tone::Ok),
    ("Pending", Tone::Warning),
    ("Waiting", Tone::Warning),
    ("Evicted", Tone::Error),
    ("Succeeded", Tone::Success),
    ("Failed", Tone::Error),
    ("Terminating", Tone::Terminated),
    ("Finalizing", Tone::Terminated),
];

fn deletion(object: &Value) -> Option<&'static str> {
    object.has("/metadata/deletionTimestamp").then(|| {
        if object.list("/metadata/finalizers").is_empty() { "Terminating" } else { "Finalizing" }
    })
}

pub(crate) fn pod_status(pod: &Value) -> &str {
    if pod.str("/status/reason") == "Evicted" {
        return "Evicted";
    }
    if pod.has("/metadata/deletionTimestamp") {
        if container_statuses(pod).any(|s| s.has("/state/running") || s.has("/state/waiting")) {
            return "Terminating";
        } else if !pod.list("/metadata/finalizers").is_empty() {
            return "Finalizing";
        }
    }
    match pod.str("/status/phase") {
        "" => "Waiting",
        phase => phase,
    }
}

/// Regular, init and ephemeral containers, in this order.
pub(crate) const CONTAINERS: [(&str, &str); 3] = [
    ("/spec/containers", "/status/containerStatuses"),
    ("/spec/initContainers", "/status/initContainerStatuses"),
    ("/spec/ephemeralContainers", "/status/ephemeralContainerStatuses"),
];

pub(crate) fn container_statuses(pod: &Value) -> impl Iterator<Item = &Value> {
    CONTAINERS.iter().flat_map(|(_, statuses)| pod.list(statuses))
}

pub(crate) fn state_name(state: &Value) -> &str {
    state.as_object().and_then(|s| s.keys().next()).map_or("", String::as_str)
}

pub fn brick(container: &Value, status: &Value, group: usize) -> Brick {
    let (state, last) = (state_name(status.at("/state")), state_name(status.at("/lastState")));
    let (ready, restarts) = (status.flag("/ready"), status.int("/restartCount"));
    let (tone, filled) = if state == "terminated" || group == 2 && last == "terminated" {
        (Tone::Terminated, false)
    } else if group == 2 {
        (Tone::Info, true)
    } else if ready && restarts > 0 {
        // Freelens draws an orange outline around the green square.
        (Tone::Ok, false)
    } else if ready {
        (Tone::Ok, true)
    } else if state == "running" || state == "waiting" {
        (Tone::Warning, true)
    } else {
        (Tone::Vague, true)
    };
    let mut tip = format!("{} {state}", container.str("/name"));
    for (on, note) in [(group == 1, ", init"), (group == 2, ", ephemeral"), (restarts > 0, ", restarted"), (ready, ", ready")] {
        if on {
            tip.push_str(note);
        }
    }
    let detail = status.at("/state").at(&format!("/{state}"));
    if state == "terminated" {
        tip.push_str(&format!(" - {} (exit code: {})", detail.str("/reason"), detail.int("/exitCode")));
    }
    for (key, value) in detail.pairs("") {
        tip.push_str(&format!("\n{key}: {}", text(value)));
    }
    Brick { tone, filled, tip: tip.into() }
}

pub(crate) fn bricks(pod: &Value) -> Vec<Brick> {
    CONTAINERS
        .iter()
        .enumerate()
        .flat_map(|(group, (containers, statuses))| {
            let statuses = pod.list(statuses);
            pod.list(containers).iter().map(move |c| {
                let status = statuses.iter().find(|s| s.str("/name") == c.str("/name")).unwrap_or(&Value::Null);
                brick(c, status, group)
            })
        })
        .collect()
}

/// The init containers that run as long as the pod.
pub(crate) fn sidecars(pod: &Value) -> impl Iterator<Item = &Value> {
    pod.list("/spec/initContainers").iter().filter(|c| c.str("/restartPolicy") == "Always")
}

/// Whether a pod needs attention, by the rules of Freelens.
pub(crate) fn has_issues(pod: &Value) -> bool {
    match pod.str("/status/phase") {
        "Succeeded" => return false,
        "" | "Failed" | "Pending" | "Unknown" => return true,
        _ => {}
    }
    if container_statuses(pod).any(|s| s.str("/state/waiting/reason") == "CrashLoopBackOff") {
        return true;
    }
    let is_true = |kind: &str| {
        pod.list("/status/conditions").iter().any(|c| c.str("/type") == kind && c.str("/status") == "True")
    };
    if is_true("Ready") {
        return false;
    }
    let unready = |container: &Value| {
        let name = container.str("/name");
        match container_statuses(pod).find(|s| s.str("/name") == name) {
            None => true,
            Some(s) => !s.flag("/ready") && s.at("/state/terminated/exitCode").as_i64() != Some(0),
        }
    };
    sidecars(pod).chain(pod.list("/spec/containers")).any(unready)
        || pod.list("/spec/readinessGates").iter().any(|g| !is_true(g.str("/conditionType")))
}

/// What a pod with issues says about them: its own message, then its containers, then its conditions.
fn issue(pod: &Value) -> String {
    let line = |parts: &[&str]| parts.iter().filter(|p| !p.is_empty()).copied().collect::<Vec<_>>().join(": ");
    let mut lines = vec![line(&[pod.str("/status/reason"), pod.str("/status/message")])];
    lines.extend(container_statuses(pod).map(|s| {
        let (name, waiting, ended) = (s.str("/name"), s.at("/state/waiting"), s.at("/state/terminated"));
        match ended.at("/exitCode").as_i64() {
            Some(code) if code != 0 => line(&[name, ended.str("/reason"), &format!("exit code {code}"), ended.str("/message").trim()]),
            _ if waiting.has("/reason") => line(&[name, waiting.str("/reason"), waiting.str("/message")]),
            _ => String::new(),
        }
    }));
    lines.retain(|l| !l.is_empty());
    if lines.is_empty() {
        let bad = pod.list("/status/conditions").iter().filter(|c| c.str("/status") == "False" && c.has("/message"));
        lines.extend(bad.map(|c| line(&[c.str("/reason"), c.str("/message")])));
        // Ready and ContainersReady say the same.
        lines.dedup();
    }
    if lines.is_empty() { format!("The pod is not ready: {}", pod_status(pod)) } else { lines.join("\n") }
}

pub fn pod(pod: &Value) -> Cells {
    let ports: Vec<_> =
        pod.list("/spec/containers").iter().flat_map(|c| c.list("/ports")).map(|p| p.int("/containerPort")).collect();
    let of_sidecars = pod.list("/status/initContainerStatuses").iter().filter(|s| sidecars(pod).any(|c| c.str("/name") == s.str("/name")));
    let restarts = pod.list("/status/containerStatuses").iter().chain(of_sidecars).map(|s| s.int("/restartCount")).sum();
    let owner = pod.list("/metadata/ownerReferences").first();
    vec![
        if has_issues(pod) { Cell::Issue(Box::new(Issue { own: issue(pod).into(), event: None })) } else { Cell::Empty },
        Cell::Bricks(bricks(pod).into()),
        match ports.first() {
            None => Cell::text(shared("-")),
            Some(first) => {
                Cell::Number(*first as f64, ports.iter().map(i64::to_string).collect::<Vec<_>>().join(", ").into())
            }
        },
        // The page adds the usage, which comes from another API.
        Cell::Empty,
        Cell::Empty,
        num(restarts),
        owner.map_or(Cell::Empty, |o| {
            match link(o.str("/apiVersion"), o.str("/kind"), Some(pod.str("/metadata/namespace")), o.str("/name")) {
                Cell::Link(_, target) => Cell::Link(target.kind.clone(), target),
                other => other,
            }
        }),
        Cell::text(pod.str("/status/podIP")),
        link("v1", "Node", None, pod.str("/spec/nodeName")),
        Cell::text(shared(pod.str("/status/qosClass"))),
        status(pod_status(pod), POD_STATUS),
        Cell::Empty,
    ]
}

/// The colour of a condition type. Freelens colours only the types it knows.
pub(crate) fn condition_tone(kind: &str) -> Tone {
    match kind {
        "OutOfDisk" | "InvalidLicense" => Tone::Hex(0xce3933),
        "NetworkUnavailable" => Tone::Hex(0x812727),
        "MemoryPressure" => Tone::Hex(0x901995),
        "DiskPressure" => Tone::Hex(0xcc8d00),
        "PIDPressure" | "PidPressure" => Tone::Hex(0x068dbf),
        "SchedulingDisabled" => Tone::Hex(0xff9800),
        "Ready" | "Complete" => Tone::Success,
        "Cordoned" | "Pending" => Tone::Warning,
        "Available" | "AbleToScale" | "KernelReady" | "ContainerRuntimeReady" | "StorageReady" | "NetworkingReady" | "RecommendationProvided"
        | "PodScheduled" | "Initialized" | "PodReadyToStartContainers" | "Established" | "NamesAccepted" => Tone::Ok,
        "Progressing" | "ScalingActive" | "FetchingHistory" | "ContainersReady" | "UpdateInProgress" => Tone::Info,
        "ReplicaFailure" | "Failed" | "Unschedulable" | "RecommendationMissing" | "ConfigUnsupported" | "UpdateModeUnsupported" => Tone::Error,
        kind if super::gateway::NEGATIVE.contains(&kind) => Tone::Error,
        "ScalingLimited" | "LowConfidence" | "NoPodsMatched" => Tone::SoftError,
        _ => Tone::Plain,
    }
}

/// The conditions that are true, the newest first, with `Ready` always shown and always first.
fn conditions(object: &Value) -> Cell {
    let mut list: Vec<_> = object
        .list("/status/conditions")
        .iter()
        .filter(|c| c.str("/status") == "True" || c.str("/type") == "Ready")
        .collect();
    list.sort_by_key(|c| (c.str("/type") != "Ready", std::cmp::Reverse(c.time("/lastTransitionTime"))));
    Cell::Tags(
        list.iter()
            .map(|c| {
                let kind = c.str("/type");
                if c.str("/status") == "True" { (shared(kind), condition_tone(kind)) } else { (format!("Not{kind}").into(), Tone::Error) }
            })
            .collect(),
    )
}

fn label<'a>(object: &'a Value, keys: &[&str]) -> &'a str {
    let labels = object.at("/metadata/labels");
    keys.iter().find_map(|k| labels.get(*k)?.as_str()).unwrap_or_default()
}

fn capacity_type(node: &Value) -> String {
    let get = |key| label(node, &[key]);
    let (karpenter, eks) = (get("karpenter.sh/capacity-type"), get("eks.amazonaws.com/capacityType"));
    let (gke, aks) = (get("cloud.google.com/gke-provisioning"), get("kubernetes.azure.com/scalesetpriority"));
    if !karpenter.is_empty() {
        karpenter.into()
    } else if !eks.is_empty() {
        eks.to_lowercase().replace('_', "-")
    } else if !gke.is_empty() {
        if gke == "standard" { "on-demand".into() } else { gke.into() }
    } else if get("cloud.google.com/gke-spot") == "true" {
        "spot".into()
    } else if get("cloud.google.com/gke-preemptible") == "true" {
        "preemptible".into()
    } else if !aks.is_empty() {
        let aks = aks.to_lowercase();
        if aks == "regular" { "on-demand".into() } else { aks }
    } else {
        String::new()
    }
}

pub(crate) fn node_roles(node: &Value) -> String {
    let labels = || node.pairs("/metadata/labels");
    let mut roles: Vec<&str> = labels()
        .filter_map(|(k, _)| k.strip_prefix("node-role.kubernetes.io/"))
        .filter(|role| !role.is_empty())
        .collect();
    for key in ["kubernetes.io/role", "node.kubernetes.io/role"] {
        roles.extend(labels().filter(|(k, _)| *k == key).filter_map(|(_, v)| v.as_str()));
    }
    roles.join(", ")
}

/// `key=value:effect`, as kubectl writes it.
pub(crate) fn taint(taint: &Value) -> String {
    let (key, effect) = (taint.str("/key"), taint.str("/effect"));
    match taint.str("/value") {
        "" => format!("{key}:{effect}"),
        value => format!("{key}={value}:{effect}"),
    }
}

pub fn node(node: &Value) -> Cells {
    let address = |kind| node.list("/status/addresses").iter().find(|a| a.str("/type") == kind).map_or("", |a| a.str("/address"));
    let or_unknown = |text: &str| Cell::text(if text.is_empty() { "<unknown>" } else { text });
    let unschedulable = node.flag("/spec/unschedulable");
    let mut active = match conditions(node) {
        Cell::Tags(tags) => tags.into_vec(),
        _ => Vec::new(),
    };
    if unschedulable {
        active.push(("SchedulingDisabled".into(), condition_tone("SchedulingDisabled")));
    }
    // `overview::fill_node` adds the numbers in use.
    let meter = |name| {
        let allocatable = node.at("/status/allocatable").get(name).and_then(|v| format::quantity(&text(v)));
        Cell::Meter(Box::new(Meter { allocatable: allocatable.unwrap_or_default(), ..Default::default() }))
    };
    vec![
        meter("cpu"),
        meter("memory"),
        meter("ephemeral-storage"),
        meter("pods"),
        Cell::text(label(node, &["node.kubernetes.io/instance-type", "beta.kubernetes.io/instance-type"])),
        Cell::text(label(
            node,
            &[
                "eks.amazonaws.com/nodegroup",
                "karpenter.sh/nodepool",
                "karpenter.k8s.aws/ec2nodeclass",
                "cloud.google.com/gke-nodepool",
                "kubernetes.azure.com/agentpool",
                "kops.k8s.io/instancegroup",
                "agentpool",
            ],
        )),
        Cell::text(capacity_type(node)),
        Cell::text(node_roles(node)),
        Cell::Count(node.list("/spec/taints").iter().map(|t| shared(&taint(t))).collect()),
        or_unknown(node.str("/status/nodeInfo/kubeletVersion")),
        or_unknown(node.str("/status/nodeInfo/kernelVersion")),
        Cell::text(address("InternalIP")),
        Cell::Bool(!unschedulable),
        Cell::Tags(active.into()),
    ]
}

pub fn deployment(d: &Value) -> Cells {
    let (total, available) = (d.int("/status/replicas"), d.int("/status/availableReplicas"));
    vec![
        Cell::text(format!("{available}/{total}")),
        num(d.int("/status/readyReplicas")),
        num(d.int("/spec/replicas")),
        num(d.int("/status/updatedReplicas")),
        num(available),
        conditions(d),
    ]
}

fn tags(items: Vec<String>) -> Cell {
    if items.is_empty() { Cell::Empty } else { Cell::Tags(items.into_iter().map(|l| (l.into(), Tone::Vague)).collect()) }
}

pub fn daemon_set(d: &Value) -> Cells {
    vec![
        num(d.int("/status/desiredNumberScheduled")),
        num(d.int("/status/currentNumberScheduled")),
        num(d.int("/status/numberReady")),
        num(d.int("/status/updatedNumberScheduled")),
        num(d.int("/status/numberAvailable")),
        tags(d.labels("/spec/template/spec/nodeSelector")),
    ]
}

pub fn stateful_set(s: &Value) -> Cells {
    vec![num(s.int("/status/readyReplicas")), num(s.int("/spec/replicas"))]
}

pub fn replica_set(r: &Value) -> Cells {
    vec![num(r.int("/spec/replicas")), num(r.int("/status/availableReplicas")), num(r.int("/status/readyReplicas"))]
}

pub fn replication_controller(r: &Value) -> Cells {
    // Freelens has the total under "Desired" and the wanted number under "Current". Here each is in its column.
    vec![
        num(r.int("/spec/replicas")),
        num(r.int("/status/replicas")),
        num(r.int("/status/readyReplicas")),
        tags(r.labels("/spec/selector")),
    ]
}

pub(crate) fn job_status(job: &Value) -> Cell {
    // Freelens ignores the status, so there a resumed job stays "Suspended".
    let has = |kind: &str| job.list("/status/conditions").iter().any(|c| c.str("/type") == kind && c.str("/status") == "True");
    let text = if has("Complete") {
        "Complete"
    } else if has("Failed") {
        "Failed"
    } else if let Some(deletion) = deletion(job) {
        deletion
    } else if has("Suspended") {
        "Suspended"
    } else if has("FailureTarget") {
        "FailureTarget"
    } else if !job.has("/status/startTime") {
        "Pending"
    } else {
        "Running"
    };
    let tones = [
        ("Complete", Tone::Success),
        ("Failed", Tone::Error),
        ("FailureTarget", Tone::Error),
        ("Running", Tone::Ok),
        ("Pending", Tone::Warning),
        ("Suspended", Tone::Warning),
        ("Terminating", Tone::Terminated),
        ("Finalizing", Tone::Terminated),
    ];
    status(text, &tones)
}

pub fn job(j: &Value) -> Cells {
    let started = j.time("/status/startTime");
    let duration = match (started, j.time("/status/completionTime")) {
        (Some(from), Some(to)) => Cell::Number((to - from) as f64, format::age(to - from).into()),
        // Still runs, so its duration grows like an age.
        (Some(from), None) => Cell::Age(from),
        _ => Cell::Empty,
    };
    vec![
        Cell::Bool(!j.flag("/spec/suspend")),
        job_status(j),
        num(j.int("/status/succeeded")),
        num(j.int("/spec/completions")),
        num(j.int("/spec/parallelism")),
        duration,
    ]
}

/// A schedule such as `0 0 31 2 *` that no date matches.
pub(crate) fn never_runs(schedule: &str) -> bool {
    let stamps: Vec<_> = schedule.split(' ').collect();
    let at = |from_end: usize| stamps.len().checked_sub(from_end).and_then(|i| stamps.get(i)?.parse::<usize>().ok());
    let days = [31, 29, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    !schedule.starts_with('@')
        && matches!((at(3), at(2)), (Some(day), Some(month)) if days.get(month.wrapping_sub(1)).is_some_and(|last| day > *last))
}

pub fn cron_job(c: &Value) -> Cells {
    let schedule = c.str("/spec/schedule");
    vec![
        Cell::text(if never_runs(schedule) { "never" } else { schedule }),
        Cell::text(c.str("/spec/timeZone")),
        Cell::Bool(!c.flag("/spec/suspend")),
        num(i64::try_from(c.list("/status/active").len()).unwrap_or(i64::MAX)),
        c.time("/status/lastScheduleTime").map_or(Cell::text("-"), Cell::Age),
    ]
}

/// The names only. The values stay out of the list.
fn keys(object: &Value, paths: &[&str]) -> Cell {
    let names: Vec<_> = paths.iter().flat_map(|p| object.pairs(p)).map(|(k, _)| k.as_str()).collect();
    Cell::text(names.join(", "))
}

pub fn config_map(c: &Value) -> Cells {
    vec![keys(c, &["/data", "/binaryData"])]
}

pub fn secret(s: &Value) -> Cells {
    vec![keys(s, &["/data"]), Cell::text(s.str("/type"))]
}

/// The current and wanted value of each metric.
pub(crate) fn hpa_metrics(hpa: &Value) -> Vec<String> {
    let name = |metric: &Value| {
        let source = metric_source(metric);
        [source.str("/name"), source.str("/metric/name"), source.str("/metricName")].into_iter().find(|n| !n.is_empty()).unwrap_or("").to_owned()
    };
    let value = |target: &Value, kind: &str| {
        let average = text(target.at("/averageValue"));
        match kind {
            "Resource" | "ContainerResource" => {
                target.at("/averageUtilization").as_i64().map_or(average, |percent| format!("{percent}%"))
            }
            "Pods" => average,
            _ if target.has("/value") => text(target.at("/value")),
            "External" if !average.is_empty() => format!("{average} (avg)"),
            _ => average,
        }
    };
    let or_unknown = |v: String| if v.is_empty() { "unknown".into() } else { v };
    hpa.list("/spec/metrics")
        .iter()
        .map(|metric| {
            let kind = metric.str("/type");
            let current = hpa.list("/status/currentMetrics").iter().find(|c| c.str("/type") == kind && name(c) == name(metric));
            let current = current.map(|c| value(metric_source(c).at("/current"), kind)).unwrap_or_default();
            format!("{} / {}", or_unknown(current), or_unknown(value(metric_source(metric).at("/target"), kind)))
        })
        .collect()
}

pub(crate) fn metric_source(metric: &Value) -> &Value {
    metric.at(match metric.str("/type") {
        "Resource" => "/resource",
        "Pods" => "/pods",
        "Object" => "/object",
        "External" => "/external",
        "ContainerResource" => "/containerResource",
        _ => "/none",
    })
}

pub fn hpa(h: &Value) -> Cells {
    let metrics = hpa_metrics(h);
    let shown = match metrics.as_slice() {
        [] => "--".into(),
        [one] => one.clone(),
        [first, rest @ ..] => format!("{first} +{} more...", rest.len()),
    };
    vec![
        Cell::text(shown),
        num(h.int("/spec/minReplicas")),
        num(h.int("/spec/maxReplicas")),
        num(h.int("/status/currentReplicas")),
        conditions(h),
    ]
}

pub fn vpa(v: &Value) -> Cells {
    let mode = v.at("/spec/updatePolicy/updateMode").as_str().unwrap_or("Auto");
    vec![Cell::text(mode), conditions(v)]
}

pub fn pdb(p: &Value) -> Cells {
    let or_none = |v: &Value| if v.is_null() { Cell::text("N/A") } else { v.as_i64().map_or_else(|| Cell::text(text(v)), num) };
    vec![
        or_none(p.at("/spec/minAvailable")),
        or_none(p.at("/spec/maxUnavailable")),
        num(p.int("/status/currentHealthy")),
        num(p.int("/status/desiredHealthy")),
    ]
}

pub fn priority_class(p: &Value) -> Cells {
    vec![num(p.int("/value")), Cell::text(p.flag("/globalDefault").to_string())]
}

pub fn runtime_class(r: &Value) -> Cells {
    vec![Cell::text(r.str("/handler"))]
}

pub fn lease(l: &Value) -> Cells {
    vec![Cell::text(l.str("/spec/holderIdentity"))]
}

fn count(object: &Value, path: &str) -> Cells {
    vec![num(i64::try_from(object.list(path).len()).unwrap_or(i64::MAX))]
}

pub fn webhooks(w: &Value) -> Cells {
    count(w, "/webhooks")
}

pub fn validating_policy(p: &Value) -> Cells {
    count(p, "/spec/validations")
}

pub fn mutating_policy(p: &Value) -> Cells {
    count(p, "/spec/mutations")
}

pub fn validating_binding(b: &Value) -> Cells {
    vec![Cell::text(b.str("/spec/policyName")), Cell::text(text(b.at("/spec/validationActions")))]
}

pub fn mutating_binding(b: &Value) -> Cells {
    vec![Cell::text(b.str("/spec/policyName"))]
}

pub(crate) fn service_port(port: &Value) -> String {
    let (own, target, node) = (text(port.at("/port")), text(port.at("/targetPort")), port.int("/nodePort"));
    let target = if node != 0 {
        format!(":{node}")
    } else if own != target && !target.is_empty() {
        format!(":{target}")
    } else {
        String::new()
    };
    format!("{own}{target}/{}", port.at("/protocol").as_str().unwrap_or("TCP"))
}

pub(crate) fn external_ips(service: &Value) -> Vec<String> {
    let balancers = service.list("/status/loadBalancer/ingress");
    if balancers.is_empty() {
        return service.texts("/spec/externalIPs");
    }
    balancers.iter().map(|b| if b.has("/ip") { b.str("/ip") } else { b.str("/hostname") }.to_owned()).collect()
}

pub fn service(s: &Value) -> Cells {
    let external = external_ips(s);
    let kind = s.str("/spec/type");
    let ports: Vec<_> = s.list("/spec/ports").iter().map(service_port).collect();
    let state = if kind != "LoadBalancer" || !external.is_empty() { "Active" } else { "Pending" };
    vec![
        Cell::text(shared(if kind.is_empty() { "-" } else { kind })),
        Cell::text(s.str("/spec/clusterIP")),
        Cell::text(if external.is_empty() { shared("-") } else { external.join(", ").into() }),
        Cell::text(ports.join(", ")),
        status(state, &[("Active", Tone::Ok), ("Pending", Tone::Warning)]),
    ]
}

pub fn endpoint_slice(e: &Value) -> Cells {
    let ports: Vec<_> = e
        .list("/ports")
        .iter()
        .map(|p| format!("{}/{}", text(p.at("/port")), p.at("/protocol").as_str().unwrap_or("TCP")))
        .collect();
    let addresses: Vec<_> = e.list("/endpoints").iter().flat_map(|e| e.texts("/addresses")).collect();
    vec![Cell::text(e.str("/addressType")), Cell::text(ports.join(", ")), Cell::text(addresses.join(", "))]
}

pub fn endpoints(e: &Value) -> Cells {
    let list: Vec<_> = e
        .list("/subsets")
        .iter()
        .flat_map(|subset| {
            subset.list("/addresses").iter().flat_map(|a| {
                let ports = subset.list("/ports");
                if ports.is_empty() {
                    vec![a.str("/ip").to_owned()]
                } else {
                    ports.iter().map(|p| format!("{}:{}", a.str("/ip"), p.int("/port"))).collect()
                }
            })
        })
        .collect();
    vec![Cell::text(if list.is_empty() { "<none>".into() } else { list.join(", ") })]
}

/// The URL and the service of each path of an ingress.
pub(crate) fn ingress_routes(ingress: &Value) -> Vec<(String, String)> {
    let protocol = if ingress.list("/spec/tls").is_empty() { "http" } else { "https" };
    ingress
        .list("/spec/rules")
        .iter()
        .flat_map(|rule| {
            let host = rule.at("/host").as_str().unwrap_or("*");
            rule.list("/http/paths").iter().map(move |p| {
                let backend = p.at("/backend");
                let service = if backend.has("/service") {
                    let port = backend.at("/service/port");
                    let port = if port.has("/number") { port.at("/number") } else { port.at("/name") };
                    format!("{}:{}", backend.str("/service/name"), text(port))
                } else {
                    backend.str("/resource/name").to_owned()
                };
                (format!("{protocol}://{host}{}", p.at("/path").as_str().unwrap_or("/")), service)
            })
        })
        .collect()
}

/// The first texts, and how many more there are.
fn first(items: &[String], shown: usize) -> String {
    let mut out = items.iter().take(shown).cloned().collect::<Vec<_>>().join(", ");
    if items.len() > shown {
        out.push_str(&format!(" +{} more", items.len() - shown));
    }
    out
}

pub fn ingress(i: &Value) -> Cells {
    let class = match i.str("/spec/ingressClassName") {
        "" => i.at("/metadata/annotations").get("kubernetes.io/ingress.class").and_then(Value::as_str).unwrap_or(""),
        class => class,
    };
    let balancers: Vec<_> = i
        .list("/status/loadBalancer/ingress")
        .iter()
        .map(|a| if a.has("/hostname") { a.str("/hostname") } else { a.str("/ip") }.to_owned())
        .collect();
    let routes: Vec<_> = ingress_routes(i).into_iter().map(|(url, service)| format!("{url} ⇢ {service}")).collect();
    vec![Cell::text(class), Cell::text(first(&balancers, 1)), Cell::text(first(&routes, 1))]
}

pub fn ingress_class(i: &Value) -> Cells {
    vec![
        Cell::text(i.str("/spec/controller")),
        Cell::text(i.str("/spec/parameters/apiGroup")),
        Cell::text(i.str("/spec/parameters/scope")),
        Cell::text(i.str("/spec/parameters/kind")),
    ]
}

pub fn network_policy(n: &Value) -> Cells {
    vec![Cell::text(text(n.at("/spec/policyTypes")))]
}

const VOLUME_STATUS: &[(&str, Tone)] = &[
    ("Bound", Tone::Ok),
    ("Available", Tone::Success),
    ("Released", Tone::Warning),
    ("Pending", Tone::Warning),
    ("Failed", Tone::Error),
    ("Lost", Tone::Error),
];

fn quantity(value: &str) -> Cell {
    if value.is_empty() { Cell::text("-") } else { Cell::Number(format::quantity(value).unwrap_or(0.), value.into()) }
}

fn storage_class_link(object: &Value) -> Cell {
    link("storage.k8s.io/v1", "StorageClass", None, object.str("/spec/storageClassName"))
}

fn phase(object: &Value) -> Cell {
    let phase = object.str("/status/phase");
    status(if phase.is_empty() { "-" } else { phase }, VOLUME_STATUS)
}

pub fn pvc(p: &Value) -> Cells {
    // The page adds the usage, which comes from metrics, and the pods, which come from the pod list.
    vec![storage_class_link(p), quantity(p.str("/spec/resources/requests/storage")), Cell::Meter(Box::default()), Cell::Empty, phase(p)]
}

pub fn pv(p: &Value) -> Cells {
    let claim = p.at("/spec/claimRef");
    vec![
        storage_class_link(p),
        quantity(p.str("/spec/capacity/storage")),
        // The page adds the usage, which comes from metrics.
        Cell::Meter(Box::default()),
        link("v1", "PersistentVolumeClaim", Some(claim.str("/namespace")), claim.str("/name")),
        phase(p),
    ]
}

pub(crate) fn is_default_class(class: &Value) -> bool {
    let annotations = class.at("/metadata/annotations");
    ["storageclass.kubernetes.io/is-default-class", "storageclass.beta.kubernetes.io/is-default-class", "ingressclass.kubernetes.io/is-default-class"]
        .iter()
        .any(|key| annotations.get(*key).and_then(Value::as_str) == Some("true"))
}

pub fn storage_class(s: &Value) -> Cells {
    vec![
        Cell::text(s.str("/provisioner")),
        Cell::text(s.at("/reclaimPolicy").as_str().unwrap_or("Delete")),
        if is_default_class(s) { Cell::text("Yes") } else { Cell::Empty },
    ]
}

pub fn volume_attachment(v: &Value) -> Cells {
    let attached = v.flag("/status/attached");
    let tone = if v.has("/status/attachError") || v.has("/status/detachError") {
        Tone::Error
    } else if attached {
        Tone::Ok
    } else {
        Tone::Warning
    };
    vec![
        Cell::text(v.str("/spec/attacher")),
        link("v1", "Node", None, v.str("/spec/nodeName")),
        link("v1", "PersistentVolume", None, v.str("/spec/source/persistentVolumeName")),
        Cell::Status(if attached { "Yes" } else { "No" }.into(), tone),
    ]
}

pub fn namespace(n: &Value) -> Cells {
    let state = match deletion(n) {
        Some("Finalizing") => "Finalizing",
        _ => n.at("/status/phase").as_str().unwrap_or("-"),
    };
    let tones = [("Active", Tone::Ok), ("Terminating", Tone::Terminated), ("Finalizing", Tone::Terminated)];
    vec![tags(n.labels("/metadata/labels")), status(state, &tones)]
}

pub(crate) fn event_last_seen(event: &Value) -> Option<i64> {
    ["/series/lastObservedTime", "/lastTimestamp", "/firstTimestamp", "/eventTime", "/metadata/creationTimestamp"]
        .iter()
        .find_map(|path| seconds(event.str(path)))
}

pub(crate) fn event_count(event: &Value) -> i64 {
    [event.int("/series/count"), event.int("/count")].into_iter().find(|n| *n != 0).unwrap_or(1)
}

pub(crate) fn event_object(event: &Value) -> ObjectRef {
    let object = event.at("/involvedObject");
    ObjectRef {
        api_version: shared(object.str("/apiVersion")),
        kind: shared(object.str("/kind")),
        namespace: object.at("/namespace").as_str().map(Into::into),
        name: object.str("/name").into(),
    }
}

pub fn event(e: &Value) -> Cells {
    let warning = e.str("/type") == "Warning";
    let target = event_object(e);
    let source = if e.has("/source/component") {
        format!("{} {}", e.str("/source/component"), e.str("/source/host"))
    } else if e.str("/reportingComponent").is_empty() {
        "<unknown>".into()
    } else {
        format!("{} {}", e.str("/reportingComponent"), e.str("/reportingInstance"))
    };
    vec![
        Cell::text(shared(e.str("/type"))),
        Cell::Status(e.str("/reason").into(), if warning { Tone::Error } else { Tone::Plain }),
        Cell::text(e.str("/message").trim()),
        Cell::Link(format!("{}: {}", target.kind, target.name).into(), Box::new(target)),
        Cell::text(source.trim_end()),
        num(event_count(e)),
        event_last_seen(e).map_or(Cell::Empty, Cell::Age),
    ]
}

pub(crate) fn subjects(binding: &Value) -> (String, String) {
    let list = binding.list("/subjects");
    let mut kinds: Vec<_> = list.iter().map(|s| s.str("/kind")).collect();
    kinds.sort_unstable();
    kinds.dedup();
    let names: Vec<_> = list.iter().map(|s| s.str("/name")).collect();
    (kinds.join(", "), names.join(", "))
}

pub fn role_binding(b: &Value) -> Cells {
    let (kinds, names) = subjects(b);
    let (kind, name) = (b.str("/roleRef/kind"), b.str("/roleRef/name"));
    let namespace = (kind == "Role").then(|| b.str("/metadata/namespace"));
    vec![link("rbac.authorization.k8s.io/v1", kind, namespace, name), Cell::text(kinds), Cell::text(names)]
}

pub fn psp(p: &Value) -> Cells {
    vec![
        Cell::text(if p.flag("/spec/privileged") { "Yes" } else { "No" }),
        Cell::text(text(p.at("/spec/volumes"))),
    ]
}

pub(crate) fn csr_state(csr: &Value) -> Cell {
    let has = |kind: &str| {
        csr.list("/status/conditions").iter().any(|c| c.str("/type") == kind && c.str("/status") == "True")
    };
    let mut states = vec![if has("Denied") {
        "Denied"
    } else if has("Approved") {
        "Approved"
    } else {
        "Pending"
    }];
    if has("Failed") {
        states.push("Failed");
    }
    if !csr.str("/status/certificate").is_empty() {
        states.push("Issued");
    }
    let tone = if states.contains(&"Denied") || states.contains(&"Failed") {
        Tone::Error
    } else if states.contains(&"Pending") {
        Tone::Warning
    } else {
        Tone::Ok
    };
    Cell::Status(states.join(", ").into(), tone)
}

pub fn csr(c: &Value) -> Cells {
    vec![
        Cell::text(c.str("/spec/signerName")),
        Cell::text(c.str("/spec/username")),
        c.at("/spec/expirationSeconds").as_i64().map_or(Cell::Empty, |s| Cell::Number(s as f64, format::age(s).into())),
        csr_state(c),
    ]
}

pub fn crd(c: &Value) -> Cells {
    let kind = c.str("/spec/names/kind");
    let target = Kind::custom(c).map(|k| ObjectRef {
        api_version: k.api.api_version.as_str().into(),
        kind: kind.into(),
        namespace: None,
        name: "".into(),
    });
    vec![
        // A link without a name opens the list.
        target.map_or_else(|| Cell::text(kind), |t| Cell::Link(kind.into(), Box::new(t))),
        Cell::text(c.str("/spec/group")),
        Cell::text(preferred_version(c).map_or("", |v| v.str("/name"))),
        Cell::text(text(c.at("/spec/names/shortNames"))),
        Cell::text(c.str("/spec/scope")),
    ]
}
