//! The texts of the queries, the same as in Freelens. They differ in the labels that each installation has.

use super::{Provider, Scope};

/// The options of a set of queries.
struct Labels {
    /// The label with the name of the node in the series of the node exporter.
    node: &'static str,
    /// The label that the memory of the cluster is summed by.
    memory_by: &'static str,
    rate: &'static str,
}

/// `None` when the provider does not have this number.
pub(super) fn text(provider: Provider, cluster: Option<&str>, scope: &Scope, name: &str, mountpoints: &str) -> Option<String> {
    match provider {
        Provider::Lens => like_lens(&Labels { node: "kubernetes_node", memory_by: "kubernetes_name", rate: "1m" }, scope, name, mountpoints),
        Provider::Helm14 => like_lens(&Labels { node: "kubernetes_node", memory_by: "kubernetes_name", rate: "5m" }, scope, name, mountpoints),
        Provider::Helm => like_lens(&Labels { node: "node", memory_by: "component", rate: "5m" }, scope, name, mountpoints),
        Provider::Stacklight => like_lens(&Labels { node: "node", memory_by: "kubernetes_name", rate: "1m" }, scope, name, mountpoints),
        Provider::Operator | Provider::OpenShift => like_operator("instance", scope, name, mountpoints),
        // The same labels, but only `node` has the name of the node. Its `instance` is an address.
        Provider::Victoria => like_operator("node", scope, name, mountpoints),
        Provider::Gke => gke(cluster, scope, name),
    }
}

/// `memoryRequests` is `("memory", "Requests")`.
fn split(name: &str) -> (&str, &str) {
    name.split_at(name.find(|c: char| c.is_ascii_uppercase()).unwrap_or(name.len()))
}

/// The metric of kube-state-metrics that has the requests, limits or capacity.
fn state_metric(what: &str) -> Option<&'static str> {
    Some(match what {
        "Requests" => "kube_pod_container_resource_requests",
        "Limits" => "kube_pod_container_resource_limits",
        "Capacity" => "kube_node_status_capacity",
        "AllocatableCapacity" => "kube_node_status_allocatable",
        _ => return None,
    })
}

const ACTIVE_PODS: &str = r#" and on (namespace, pod) (kube_pod_status_phase{phase=~"Pending|Running"} == 1)"#;
const FREE: &str = "node_memory_MemFree_bytes";

fn like_lens(labels: &Labels, scope: &Scope, name: &str, mountpoints: &str) -> Option<String> {
    let Labels { node, memory_by, rate } = labels;
    let (resource, what) = split(name);
    match scope {
        Scope::Cluster(nodes) => {
            let more = |label: &str| if nodes.is_empty() { String::new() } else { format!(r#",{label}=~"{}""#, nodes.join("|")) };
            let only = if nodes.is_empty() { String::new() } else { format!(r#"{{{node}=~"{}"}}"#, nodes.join("|")) };
            Some(match name {
                "memoryUsage" => format!("sum(node_memory_MemTotal_bytes{only} - ({FREE}{only} + node_memory_Buffers_bytes{only} + node_memory_Cached_bytes{only})) by ({memory_by})"),
                "workloadMemoryUsage" => format!(r#"sum(container_memory_working_set_bytes{{container!="POD",container!="",image!=""{}}}) by (component)"#, more("instance")),
                "cpuUsage" => format!(r#"sum(rate(node_cpu_seconds_total{{mode=~"user|system"{}}}[{rate}]))"#, more(node)),
                "podUsage" => format!(r#"sum({{__name__=~"kubelet_running_pod_count|kubelet_running_pods"{}}})"#, more("instance")),
                "fsSize" | "fsUsage" => format!("sum({}) by ({node})", disk(name, mountpoints, &more(node))),
                _ => {
                    let resource = if resource == "pod" { "pods" } else { resource };
                    let active = if matches!(what, "Requests" | "Limits") { ACTIVE_PODS } else { "" };
                    format!(r#"sum({}{{resource="{resource}"{}}}{active}) by (component)"#, state_metric(what)?, more("node"))
                }
            })
        }
        Scope::Nodes => Some(match name {
            "memoryUsage" if *memory_by == "component" => format!("sum(node_memory_MemTotal_bytes - ({FREE} + node_memory_Buffers_bytes + node_memory_Cached_bytes)) by ({node})"),
            "memoryUsage" => format!("sum (node_memory_MemTotal_bytes - ({FREE} + node_memory_Buffers_bytes + node_memory_Cached_bytes)) by ({node})"),
            "workloadMemoryUsage" => r#"sum(container_memory_working_set_bytes{container!="POD",container!="",image!=""}) by (instance)"#.into(),
            "cpuUsage" => format!(r#"sum(rate(node_cpu_seconds_total{{mode=~"user|system"}}[{rate}])) by({node})"#),
            "fsSize" | "fsUsage" => format!("sum({}) by ({node})", disk(name, mountpoints, "")),
            _ => node_capacity(resource, what)?,
        }),
        _ => objects(scope, name, rate, false),
    }
}

/// The size of the disks, or the part of it in use.
fn disk(name: &str, mountpoints: &str, more: &str) -> String {
    let of = |metric: &str| format!(r#"node_filesystem_{metric}_bytes{{mountpoint=~"{mountpoints}"{more}}}"#);
    if name == "fsSize" { of("size") } else { format!("{} - {}", of("size"), of("avail")) }
}

fn node_capacity(resource: &str, what: &str) -> Option<String> {
    // Freelens reads what pods can use as the CPU capacity of a node.
    let what = if resource == "cpu" { "AllocatableCapacity" } else { what };
    Some(format!(r#"sum({}{{resource="{resource}"}}) by (node)"#, state_metric(what)?))
}

/// Pods, claims and ingresses. Only the spaces differ between the sets.
fn objects(scope: &Scope, name: &str, rate: &str, operator: bool) -> Option<String> {
    let comma = if operator { ", " } else { "," };
    let (resource, what) = split(name);
    Some(match scope {
        Scope::Cluster(_) | Scope::Nodes => return None,
        Scope::Pods { pods, namespace, selector } => {
            let containers = if operator { r#"container!="",image!="""# } else { r#"container!="POD",container!="",image!="""# };
            let of = format!(r#"pod=~"{pods}"{comma}namespace="{namespace}""#);
            let inner = match name {
                "cpuUsage" => format!("rate(container_cpu_usage_seconds_total{{{containers}{comma}{of}}}[{rate}])"),
                "memoryUsage" => format!("container_memory_working_set_bytes{{{containers}{comma}{of}}}"),
                "fsUsage" => format!("container_fs_usage_bytes{{{containers}{comma}{of}}}"),
                "fsWrites" | "fsReads" => {
                    let metric = if name == "fsWrites" { "writes" } else { "reads" };
                    format!(r#"rate(container_fs_{metric}_bytes_total{{container!="",image!="", pod=~"{pods}", namespace="{namespace}"}}[{rate}])"#)
                }
                "networkReceive" | "networkTransmit" => format!("rate(container_network_{}_bytes_total{{{of}}}[{rate}])", what.to_lowercase()),
                _ => format!(r#"{}{{pod=~"{pods}"{comma}resource="{resource}"{comma}namespace="{namespace}"}}"#, state_metric(what)?),
            };
            format!("sum({inner}) by ({selector})")
        }
        Scope::Claim { name: claim, namespace } => {
            let metric = match name {
                "diskUsage" => "used",
                "diskCapacity" => "capacity",
                _ => return None,
            };
            format!(r#"sum(kubelet_volume_stats_{metric}_bytes{{persistentvolumeclaim="{claim}"{comma}namespace="{namespace}"}}) by (persistentvolumeclaim, namespace)"#)
        }
        Scope::Claims => {
            let metric = match name {
                "diskUsage" => "used",
                "diskCapacity" => "capacity",
                _ => return None,
            };
            // Each node that mounts the claim has a series for the same disk.
            format!("max(kubelet_volume_stats_{metric}_bytes) by (persistentvolumeclaim, namespace)")
        }
        Scope::Ingress { name: ingress, namespace } => {
            let sent = |status: char| format!(r#"bytes_sent_sum{{ingress="{ingress}",namespace="{namespace}",status=~"^{status}\\d*"}}"#);
            let inner = match name {
                "bytesSentSuccess" => sent('2'),
                "bytesSentFailure" => sent('5'),
                "requestDurationSeconds" => format!(r#"request_duration_seconds_sum{{ingress="{ingress}"{comma}namespace="{namespace}"}}"#),
                "responseDurationSeconds" => format!(r#"response_duration_seconds_sum{{ingress="{ingress}"{comma}namespace="{namespace}"}}"#),
                _ => return None,
            };
            format!("sum(rate(nginx_ingress_controller_{inner}[{rate}])) by (ingress, namespace)")
        }
    })
}

/// The node exporter of the operator has no label with the node, so the pod of the exporter gives it.
/// `node` is the label with the name of the node in the series of the containers.
fn like_operator(node: &str, scope: &Scope, name: &str, mountpoints: &str) -> Option<String> {
    const RATE: &str = "1m";
    let (resource, what) = split(name);
    let node_of_pod = |selector: &str| format!("topk by (namespace, pod) (1, max by (namespace, pod, node) (kube_pod_info{selector}))");
    let memory = format!("(node_memory_MemTotal_bytes - ({FREE} + node_memory_Buffers_bytes + node_memory_Cached_bytes))");
    let cpu = format!(r#"sum by (pod, namespace) (rate(node_cpu_seconds_total{{mode=~"user|system"}}[{RATE}]))"#);
    let disk = || if name == "fsSize" { disk(name, mountpoints, "") } else { format!("({})", disk(name, mountpoints, "")) };
    match scope {
        Scope::Cluster(nodes) => {
            let more = |label: &str| if nodes.is_empty() { String::new() } else { format!(r#",{label}=~"{}""#, nodes.join("|")) };
            let selector = if nodes.is_empty() { String::new() } else { format!(r#"{{node=~"{}"}}"#, nodes.join("|")) };
            let join = format!(" * on (pod,namespace) group_left(node) {}", node_of_pod(&selector));
            Some(match name {
                "memoryUsage" => format!("sum({memory}{join})"),
                "workloadMemoryUsage" => format!(r#"sum(container_memory_working_set_bytes{{container!="",image!=""{}}}) by (component)"#, more(node)),
                "cpuUsage" => format!("sum({cpu}{join})"),
                "podUsage" => format!(r#"sum({{__name__=~"kubelet_running_pod_count|kubelet_running_pods"{}}})"#, more("node")),
                "fsSize" | "fsUsage" => format!("sum({}{join})", disk()),
                _ => {
                    let resource = if resource == "pod" { "pods" } else { resource };
                    let active = if matches!(what, "Requests" | "Limits") { ACTIVE_PODS } else { "" };
                    format!(r#"sum({}{{resource="{resource}"{}}}{active})"#, state_metric(what)?, more("node"))
                }
            })
        }
        Scope::Nodes => {
            let by_node = |value: &str, on: &str| format!("sum({value} * on ({on}) group_left(node) {}) by (node)", node_of_pod(""));
            Some(match name {
                "memoryUsage" => by_node(&memory, "pod, namespace"),
                "workloadMemoryUsage" => r#"sum(container_memory_working_set_bytes{container!="POD",container!="",image!=""}) by (node)"#.into(),
                "cpuUsage" => by_node(&cpu, "pod, namespace"),
                "fsSize" => by_node(&disk(), "pod,namespace"),
                "fsUsage" => by_node(&disk(), "pod, namespace"),
                _ => node_capacity(resource, what)?,
            })
        }
        _ => objects(scope, name, RATE, true),
    }
}

/// The label of a container series with the name of its node.
const NODE_OF_CONTAINER: &str = "metadata_system_node_name";

/// The metrics that GKE itself collects. They have other names and labels than the ones of Prometheus exporters.
fn gke(cluster: Option<&str>, scope: &Scope, name: &str) -> Option<String> {
    let quote = |value: &str| format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""));
    let series = |path: &str, resource: &str, matchers: &[String]| {
        let mut all = vec![format!(r#"monitored_resource="{resource}""#)];
        all.extend(matchers.iter().filter(|m| !m.is_empty()).cloned());
        all.extend(cluster.map(|c| format!("cluster_name={}", quote(c))));
        format!("kubernetes_io:{path}{{{}}}", all.join(","))
    };
    let rate = |of: String| format!("rate({of}[5m])");
    // A container series has no node, so the uptime of the container gives it.
    let with_node = |of: &str, matcher: String| {
        let uptime = series("container_uptime", "k8s_container", &[matcher]);
        format!(
            "sum by (namespace_name, pod_name) ({of}) * on (namespace_name, pod_name) group_left ({NODE_OF_CONTAINER}) (0 * bottomk by (namespace_name, pod_name) (1, {uptime}) + 1)"
        )
    };
    let part = |memory: bool| if memory { r#"memory_type="non-evictable""#.to_owned() } else { String::new() };
    let node_metric = match name {
        "memoryUsage" => "node_memory_used_bytes",
        "memoryCapacity" => "node_memory_total_bytes",
        "memoryAllocatableCapacity" => "node_memory_allocatable_bytes",
        "cpuUsage" => "node_cpu_core_usage_time",
        "cpuCapacity" => "node_cpu_total_cores",
        "cpuAllocatableCapacity" => "node_cpu_allocatable_cores",
        "fsSize" => "node_ephemeral_storage_total_bytes",
        "fsUsage" => "node_ephemeral_storage_used_bytes",
        _ => "",
    };
    let container_metric = match name {
        "workloadMemoryUsage" | "memoryUsage" => "container_memory_used_bytes",
        "memoryRequests" => "container_memory_request_bytes",
        "memoryLimits" => "container_memory_limit_bytes",
        "cpuUsage" => "container_cpu_core_usage_time",
        "cpuRequests" => "container_cpu_request_cores",
        "cpuLimits" => "container_cpu_limit_cores",
        "fsUsage" => "container_ephemeral_storage_used_bytes",
        _ => "",
    };
    match scope {
        Scope::Cluster(nodes) => {
            let only = |label: &str| if nodes.is_empty() { String::new() } else { format!(r#"{label}=~"{}""#, nodes.join("|")) };
            if name == "podUsage" {
                let uptime = series("container_uptime", "k8s_container", &[only(NODE_OF_CONTAINER)]);
                return Some(format!("count(count by (namespace_name, pod_name) ({uptime}))"));
            }
            if !node_metric.is_empty() {
                let of = series(node_metric, "k8s_node", &[part(name == "memoryUsage"), only("node_name")]);
                return Some(format!("sum({})", if name == "cpuUsage" { rate(of) } else { of }));
            }
            if container_metric.is_empty() {
                return None;
            }
            let of = series(container_metric, "k8s_container", &[part(name == "workloadMemoryUsage")]);
            Some(format!("sum({})", if nodes.is_empty() { of } else { with_node(&of, only(NODE_OF_CONTAINER)) }))
        }
        Scope::Nodes if name == "workloadMemoryUsage" => {
            let of = series(container_metric, "k8s_container", &[part(true)]);
            Some(sum_by(&with_node(&of, format!(r#"{NODE_OF_CONTAINER}!="""#)), &[("node", NODE_OF_CONTAINER)]))
        }
        Scope::Nodes if node_metric.is_empty() => None,
        Scope::Nodes => {
            let of = series(node_metric, "k8s_node", &[part(name == "memoryUsage")]);
            Some(sum_by(&if name == "cpuUsage" { rate(of) } else { of }, &[("node", "node_name")]))
        }
        Scope::Pods { pods, namespace, selector } => {
            let of_pods = [format!(r#"pod_name=~"{pods}""#), format!(r#"namespace_name="{namespace}""#)];
            let of = match name {
                "networkReceive" => rate(series("pod_network_received_bytes_count", "k8s_pod", &of_pods)),
                "networkTransmit" => rate(series("pod_network_sent_bytes_count", "k8s_pod", &of_pods)),
                _ if container_metric.is_empty() => return None,
                _ => {
                    let [pods, namespace] = of_pods;
                    let of = series(container_metric, "k8s_container", &[part(name == "memoryUsage"), pods, namespace]);
                    if name == "cpuUsage" { rate(of) } else { of }
                }
            };
            let labels: Vec<_> = selector
                .split(',')
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(|label| match label {
                    "namespace" => (label, "namespace_name"),
                    "pod" => (label, "pod_name"),
                    "container" => (label, "container_name"),
                    other => (other, other),
                })
                .collect();
            Some(sum_by(&of, &labels))
        }
        Scope::Claim { name: claim, namespace } => {
            let metric = match name {
                "diskUsage" => "pod_volume_used_bytes",
                "diskCapacity" => "pod_volume_total_bytes",
                _ => return None,
            };
            // Each pod that mounts the claim has a series for the same disk.
            let of = [format!("persistentvolumeclaim_name={}", quote(claim)), format!("persistentvolumeclaim_namespace={}", quote(namespace))];
            Some(format!("max({})", series(metric, "k8s_pod", &of)))
        }
        Scope::Claims => {
            let metric = match name {
                "diskUsage" => "pod_volume_used_bytes",
                "diskCapacity" => "pod_volume_total_bytes",
                _ => return None,
            };
            let of = series(metric, "k8s_pod", &[r#"persistentvolumeclaim_name!="""#.into()]);
            let labels = [("persistentvolumeclaim", "persistentvolumeclaim_name"), ("namespace", "persistentvolumeclaim_namespace")];
            Some(sum_by(&format!("max by (persistentvolumeclaim_name, persistentvolumeclaim_namespace) ({of})"), &labels))
        }
        Scope::Ingress { .. } => None,
    }
}

/// Sums by labels of GKE and gives them the names that Prometheus exporters use.
fn sum_by(of: &str, labels: &[(&str, &str)]) -> String {
    let join = |names: Vec<&str>| names.join(", ");
    let mut text = format!("sum by ({}) ({of})", join(labels.iter().map(|(_, own)| *own).collect()));
    let renamed: Vec<_> = labels.iter().filter(|(label, own)| label != own).collect();
    if renamed.is_empty() {
        return text;
    }
    for (label, own) in renamed {
        text = format!(r#"label_replace({text}, "{label}", "$1", "{own}", "(.*)")"#);
    }
    format!("sum by ({}) ({text})", join(labels.iter().map(|(label, _)| *label).collect()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The cases of the third column of `queries.tsv`.
    fn case(number: &str) -> (Scope, &'static str) {
        let pods = |pods: &str, selector| Scope::Pods { pods: pods.into(), namespace: "demo".into(), selector };
        let (name, namespace) = (|n: &str| n.to_owned(), "demo".to_owned());
        match number {
            "0" => (Scope::Cluster(Vec::new()), "/|/local"),
            "1" => (Scope::Cluster(vec!["n1".into(), "n2".into()]), "/"),
            "2" => (Scope::Nodes, "/|/local"),
            "3" => (pods("web-[[:alnum:]]{5}", "pod, namespace"), ""),
            "4" => (pods("p", "pod, container, namespace"), ""),
            "5" => (pods(".*", ""), ""),
            "6" => (Scope::Claim { name: name("data"), namespace }, ""),
            _ => (Scope::Ingress { name: name("site"), namespace }, ""),
        }
    }

    #[test]
    fn all_claims_at_once() {
        for provider in Provider::ALL {
            let text = |name| text(provider, None, &Scope::Claims, name, "").unwrap_or_default();
            if provider == Provider::Gke {
                assert_eq!(text("diskUsage"), r#"sum by (persistentvolumeclaim, namespace) (label_replace(label_replace(sum by (persistentvolumeclaim_name, persistentvolumeclaim_namespace) (max by (persistentvolumeclaim_name, persistentvolumeclaim_namespace) (kubernetes_io:pod_volume_used_bytes{monitored_resource="k8s_pod",persistentvolumeclaim_name!=""})), "persistentvolumeclaim", "$1", "persistentvolumeclaim_name", "(.*)"), "namespace", "$1", "persistentvolumeclaim_namespace", "(.*)"))"#);
            } else {
                assert_eq!(text("diskUsage"), "max(kubelet_volume_stats_used_bytes) by (persistentvolumeclaim, namespace)");
                assert_eq!(text("diskCapacity"), "max(kubelet_volume_stats_capacity_bytes) by (persistentvolumeclaim, namespace)");
            }
            assert_eq!(text("cpuUsage"), "");
        }
    }

    #[test]
    fn victoria_metrics_has_the_name_of_the_node_in_another_label() {
        let mut others = Vec::new();
        for number in ["0", "1", "2", "3", "4", "5", "6", "7"] {
            let (scope, mountpoints) = case(number);
            for name in ["memoryUsage", "workloadMemoryUsage", "memoryRequests", "cpuUsage", "podUsage", "fsUsage", "networkReceive", "diskUsage", "bytesSentSuccess"] {
                let [own, operator] = [Provider::Victoria, Provider::Operator].map(|provider| text(provider, None, &scope, name, mountpoints));
                if own != operator {
                    others.push((number, own.unwrap_or_default()));
                }
            }
        }
        assert_eq!(others, [("1", r#"sum(container_memory_working_set_bytes{container!="",image!="",node=~"n1|n2"}) by (component)"#.to_owned())]);
    }

    #[test]
    fn the_same_texts_as_freelens() {
        let mut count = 0;
        for line in include_str!("queries.tsv").lines().filter(|l| !l.starts_with('#')) {
            let [provider, cluster, number, name, expected] = line.split('\t').collect::<Vec<_>>()[..] else { panic!("{line}") };
            let (scope, mountpoints) = case(number);
            let provider = Provider::ALL.into_iter().find(|p| p.id() == provider).unwrap();
            let text = text(provider, Some(cluster).filter(|c| !c.is_empty()), &scope, name, mountpoints);
            assert_eq!(text.unwrap_or_default(), expected, "{line}");
            count += 1;
        }
        assert_eq!(count, 640);
    }
}
