//! Columns of every list, with the widths and default visibility of Freelens.

use super::{Column, col};

pub const PODS: &[Column] = &[
    col("name", "Name", 2.5),
    col("warning", "", 0.).fixed_order(),
    col("namespace", "Namespace", 1.),
    col("containers", "Containers", 1.),
    col("ports", "Ports", 1.2),
    col("cpuUsage", "CPU", 0.4).right(),
    col("memoryUsage", "Memory", 0.6).right(),
    col("restarts", "Restarts", 0.3),
    col("owners", "Controlled By", 1.),
    col("ip", "IP", 1.).hidden(),
    col("node", "Node", 1.).hidden(),
    col("qos", "QoS", 0.8).hidden(),
    col("age", "Age", 0.5),
    col("status", "Status", 0.7),
    col("logs", "", 0.).fixed_order(),
];
pub const HPAS: &[Column] = &[
    col("name", "Name", 1.5),
    col("namespace", "Namespace", 1.),
    col("metrics", "Metrics", 1.5).fixed_order(),
    col("min-pods", "Min Pods", 1.),
    col("max-pods", "Max Pods", 1.),
    col("replicas", "Replicas", 1.),
    col("age", "Age", 0.5),
    col("conditions", "Conditions", 1.5).fixed_order(),
];
pub const LEASES: &[Column] = &[
    col("name", "Name", 2.),
    col("namespace", "Namespace", 1.),
    col("holder", "Holder", 1.),
    col("age", "Age", 0.3),
];
pub const LIMIT_RANGES: &[Column] = &[
    col("name", "Name", 1.),
    col("namespace", "Namespace", 1.),
    col("age", "Age", 0.3),
];
pub const CONFIG_MAPS: &[Column] = &[
    col("name", "Name", 2.),
    col("namespace", "Namespace", 1.),
    col("keys", "Keys", 2.5),
    col("age", "Age", 0.5),
];
pub const MUTATING_POLICIES: &[Column] = &[
    col("name", "Name", 1.),
    col("mutations", "Mutations", 1.),
    col("age", "Age", 0.3),
];
pub const MUTATING_BINDINGS: &[Column] = &[
    col("name", "Name", 1.),
    col("policy", "Policy", 1.),
    col("age", "Age", 0.3),
];
pub const WEBHOOKS: &[Column] = &[
    col("name", "Name", 1.),
    col("webhooks", "Webhooks", 1.),
    col("age", "Age", 0.3),
];
pub const PDBS: &[Column] = &[
    col("name", "Name", 2.),
    col("namespace", "Namespace", 1.),
    col("min-available", "Min Available", 1.),
    col("max-unavailable", "Max Unavailable", 1.),
    col("current-healthy", "Current Healthy", 1.),
    col("desired-healthy", "Desired Healthy", 1.),
    col("age", "Age", 0.5),
];
pub const PRIORITY_CLASSES: &[Column] = &[
    col("name", "Name", 2.),
    col("value", "Value", 1.),
    col("global-default", "Global Default", 1.),
    col("age", "Age", 0.3),
];
pub const QUOTAS: &[Column] = &[
    col("name", "Name", 1.),
    col("namespace", "Namespace", 1.),
    col("age", "Age", 0.3),
];
pub const RUNTIME_CLASSES: &[Column] = &[
    col("name", "Name", 2.),
    col("handler", "Handler", 1.),
    col("age", "Age", 0.3),
];
pub const SECRETS: &[Column] = &[
    col("name", "Name", 1.5),
    col("namespace", "Namespace", 1.),
    col("keys", "Keys", 1.),
    col("type", "Type", 1.),
    col("age", "Age", 0.3),
];
pub const VALIDATING_POLICIES: &[Column] = &[
    col("name", "Name", 1.),
    col("validations", "Validations", 1.),
    col("age", "Age", 0.3),
];
pub const VALIDATING_BINDINGS: &[Column] = &[
    col("name", "Name", 1.),
    col("policy", "Policy", 1.),
    col("actions", "Actions", 1.),
    col("age", "Age", 0.3),
];
pub const VPAS: &[Column] = &[
    col("name", "Name", 1.5),
    col("namespace", "Namespace", 1.),
    col("mode", "Mode", 1.),
    col("age", "Age", 0.5),
    col("conditions", "Conditions", 1.5).fixed_order(),
];
pub const CRDS: &[Column] = &[
    col("kind", "Resource", 1.5),
    col("group", "Group", 2.),
    col("version", "Version", 1.),
    col("shortNames", "Short Names", 0.5),
    col("scope", "Scope", 1.),
    col("age", "Age", 0.4),
];
pub const EVENTS: &[Column] = &[
    col("type", "Type", 1.).hidden(),
    col("reason", "Reason", 1.2),
    col("message", "Message", 3.).fixed_order(),
    col("namespace", "Namespace", 1.),
    col("object", "Involved Object", 3.),
    col("source", "Source", 1.5).fixed_order(),
    col("count", "Count", 0.4).right(),
    col("last-seen", "Last Seen", 0.7),
];
pub const NAMESPACES: &[Column] = &[
    col("name", "Name", 2.),
    col("labels", "Labels", 4.),
    col("age", "Age", 0.4),
    col("status", "Status", 1.),
];
pub const ENDPOINT_SLICES: &[Column] = &[
    col("name", "Name", 1.),
    col("namespace", "Namespace", 1.),
    col("addressType", "Address Type", 1.),
    col("ports", "Ports", 2.),
    col("endpoints", "Endpoints", 3.),
    col("age", "Age", 0.3),
];
pub const ENDPOINTS: &[Column] = &[
    col("name", "Name", 1.),
    col("namespace", "Namespace", 1.),
    col("endpoints", "Endpoints", 5.).fixed_order(),
    col("age", "Age", 0.3),
];
pub const INGRESS_CLASSES: &[Column] = &[
    col("name", "Name", 1.),
    col("controller", "Controller", 1.),
    col("apiGroup", "API Group", 1.),
    col("scope", "Scope", 1.),
    col("kind", "Kind", 1.),
    col("age", "Age", 0.3),
];
pub const INGRESSES: &[Column] = &[
    col("name", "Name", 1.),
    col("namespace", "Namespace", 1.),
    col("ingress-class", "Class", 1.),
    col("load-balancers", "LoadBalancers", 1.).fixed_order(),
    col("rules", "Rules", 3.).fixed_order(),
    col("age", "Age", 0.3),
];
pub const GATEWAYS: &[Column] = &[
    col("name", "Name", 1.5),
    col("namespace", "Namespace", 1.),
    col("class", "Class", 1.),
    col("addresses", "Addresses", 1.5),
    col("listeners", "Listeners", 0.5),
    col("status", "Status", 1.5),
    col("age", "Age", 0.4),
];
pub const GATEWAY_CLASSES: &[Column] = &[
    col("name", "Name", 1.5),
    col("controller", "Controller", 2.),
    col("description", "Description", 2.),
    col("status", "Status", 1.5),
    col("age", "Age", 0.4),
];
pub const LISTENER_SETS: &[Column] = &[
    col("name", "Name", 1.5),
    col("namespace", "Namespace", 1.),
    col("parents", "Parent", 1.),
    col("listeners", "Listeners", 0.5),
    col("status", "Status", 1.5),
    col("age", "Age", 0.4),
];
pub const ROUTES: &[Column] = &[
    col("name", "Name", 1.5),
    col("namespace", "Namespace", 1.),
    col("hostnames", "Hostnames", 2.),
    col("parents", "Parents", 1.),
    col("backends", "Backends", 1.5),
    col("status", "Status", 1.5),
    col("age", "Age", 0.4),
];
pub const PORT_ROUTES: &[Column] = &[
    col("name", "Name", 1.5),
    col("namespace", "Namespace", 1.),
    col("parents", "Parents", 1.),
    col("backends", "Backends", 1.5),
    col("status", "Status", 1.5),
    col("age", "Age", 0.4),
];
pub const BACKEND_TLS_POLICIES: &[Column] = &[
    col("name", "Name", 1.5),
    col("namespace", "Namespace", 1.),
    col("targets", "Targets", 1.5),
    col("hostname", "Hostname", 1.5),
    col("status", "Status", 1.5),
    col("age", "Age", 0.4),
];
pub const REFERENCE_GRANTS: &[Column] = &[
    col("name", "Name", 1.5),
    col("namespace", "Namespace", 1.),
    col("from", "From", 2.),
    col("to", "To", 2.),
    col("age", "Age", 0.4),
];
pub const NETWORK_POLICIES: &[Column] = &[
    col("name", "Name", 1.),
    col("namespace", "Namespace", 1.),
    col("types", "Policy Types", 1.).fixed_order(),
    col("age", "Age", 0.3),
];
pub const SERVICES: &[Column] = &[
    col("name", "Name", 1.),
    col("namespace", "Namespace", 1.),
    col("type", "Type", 0.6),
    col("cluster-ip", "Cluster IP", 1.),
    col("external-ip", "External IP", 1.).fixed_order(),
    col("port", "Ports", 1.),
    col("age", "Age", 0.4),
    col("status", "Status", 0.6),
];
pub const NODES: &[Column] = &[
    col("name", "Name", 2.),
    col("cpu", "CPU", 1.).right(),
    col("memory", "Memory", 1.2).right(),
    col("disk", "Disk", 1.).right(),
    col("pods", "Pods", 0.6).right().hidden(),
    col("instanceType", "Instance Type", 0.8).hidden(),
    col("nodeGroup", "Node Group", 1.2).hidden(),
    col("capacityType", "Capacity", 0.6).hidden(),
    col("roles", "Roles", 1.5),
    col("taints", "Taints", 0.6),
    col("version", "Version", 1.),
    col("kernelVersion", "Kernel Version", 1.3).hidden(),
    col("internalIp", "Internal IP", 1.3),
    col("age", "Age", 0.4),
    col("schedulable", "Schedulable", 0.6),
    col("condition", "Conditions", 1.7),
];
pub const PSPS: &[Column] = &[
    col("name", "Name", 1.),
    col("privileged", "Privileged", 1.),
    col("volumes", "Volumes", 2.),
    col("age", "Age", 1.),
];
pub const STORAGE_CLASSES: &[Column] = &[
    col("name", "Name", 1.),
    col("provision", "Provisioner", 1.),
    col("reclaim", "Reclaim Policy", 1.),
    col("default", "Default", 0.5).fixed_order(),
    col("age", "Age", 0.3),
];
pub const VOLUME_ATTACHMENTS: &[Column] = &[
    col("name", "Name", 2.),
    col("attacher", "Attacher", 1.5),
    col("node", "Node", 1.5),
    col("persistent-volume", "Persistent Volume", 2.),
    col("attached", "Attached", 0.6),
    col("age", "Age", 0.4),
];
pub const PVCS: &[Column] = &[
    col("name", "Name", 3.),
    col("namespace", "Namespace", 1.),
    col("storage-class", "Storage class", 1.5),
    col("size", "Size", 1.),
    col("usage", "Usage", 0.8).right(),
    col("pods", "Pods", 2.),
    col("age", "Age", 0.4),
    col("status", "Status", 1.),
];
pub const PVS: &[Column] = &[
    col("name", "Name", 3.),
    col("storage-class", "Storage Class", 1.5),
    col("capacity", "Capacity", 0.6),
    col("usage", "Usage", 0.8).right(),
    col("claim", "Claim", 3.),
    col("age", "Age", 0.4),
    col("status", "Status", 1.),
];
pub const CSRS: &[Column] = &[
    col("name", "Name", 1.5),
    col("signer", "Signer", 2.),
    col("requestor", "Requestor", 2.),
    col("requested-duration", "Requested Duration", 0.9),
    col("state", "State", 0.9),
    col("age", "Age", 0.4),
];
pub const CLUSTER_ROLE_BINDINGS: &[Column] = &[
    col("name", "Name", 1.),
    col("cluster-role", "Cluster Role", 1.),
    col("types", "Types", 1.),
    col("bindings", "Bindings", 1.),
    col("age", "Age", 0.4),
];
pub const NAME_AGE: &[Column] = &[
    col("name", "Name", 1.),
    col("age", "Age", 0.4),
];
pub const ROLE_BINDINGS: &[Column] = &[
    col("name", "Name", 1.),
    col("namespace", "Namespace", 1.),
    col("role", "Role", 1.),
    col("types", "Types", 1.),
    col("bindings", "Bindings", 1.),
    col("age", "Age", 0.4),
];
pub const NAMESPACED_NAME_AGE: &[Column] = &[
    col("name", "Name", 1.),
    col("namespace", "Namespace", 1.),
    col("age", "Age", 0.4),
];
pub const CRONJOBS: &[Column] = &[
    col("name", "Name", 1.),
    col("namespace", "Namespace", 1.),
    col("schedule", "Schedule", 1.).fixed_order(),
    col("timezone", "Timezone", 1.).fixed_order(),
    col("resumed", "Resumed", 0.4),
    col("active", "Active", 0.4),
    col("last-schedule", "Last schedule", 0.5),
    col("age", "Age", 0.3),
];
pub const DAEMONSETS: &[Column] = &[
    col("name", "Name", 1.6),
    col("namespace", "Namespace", 1.),
    col("desired", "Desired", 0.4),
    col("current", "Current", 0.4),
    col("ready", "Ready", 0.4),
    col("updated", "Updated", 0.4),
    col("available", "Available", 0.4),
    col("labels", "Node Selector", 1.5).fixed_order(),
    col("age", "Age", 0.3),
];
pub const DEPLOYMENTS: &[Column] = &[
    col("name", "Name", 1.5),
    col("namespace", "Namespace", 1.5),
    col("replicas", "Replicas", 0.4).hidden(),
    col("ready", "Ready", 0.3),
    col("desired", "Desired", 0.3),
    col("updated", "Updated", 0.3),
    col("available", "Available", 0.3),
    col("age", "Age", 0.3),
    col("condition", "Conditions", 1.5),
];
pub const JOBS: &[Column] = &[
    col("name", "Name", 2.),
    col("namespace", "Namespace", 1.),
    col("resumed", "Resumed", 0.4),
    col("status", "Status", 1.),
    col("succeeded", "Succeeded", 0.5),
    col("completions", "Completions", 0.5),
    col("parallelism", "Parallelism", 0.5),
    col("duration", "Duration", 0.4),
    col("age", "Age", 0.3),
];
pub const REPLICASETS: &[Column] = &[
    col("name", "Name", 2.),
    col("namespace", "Namespace", 1.),
    col("desired", "Desired", 0.4),
    col("current", "Current", 0.4),
    col("ready", "Ready", 1.),
    col("age", "Age", 0.3),
];
pub const REPLICATION_CONTROLLERS: &[Column] = &[
    col("name", "Name", 1.6),
    col("namespace", "Namespace", 1.),
    col("desired", "Desired", 0.4),
    col("current", "Current", 0.4),
    col("ready", "Ready", 0.4),
    col("selector", "Selector", 1.5),
];
pub const STATEFULSETS: &[Column] = &[
    col("name", "Name", 2.),
    col("namespace", "Namespace", 1.),
    col("ready", "Ready", 0.4),
    col("desired", "Desired", 0.4),
    col("age", "Age", 0.2),
];
