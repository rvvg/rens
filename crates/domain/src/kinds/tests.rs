use serde_json::json;

use super::*;
use crate::model::Tone;

fn row(kind: &str, object: Value) -> (Row, &'static Arc<Kind>) {
    let kind = KINDS.iter().find(|k| k.api.kind == kind).unwrap();
    (kind.row(&object), kind)
}

fn cell(kind: &str, object: Value, column: &str) -> Cell {
    let (row, kind) = row(kind, object);
    row.cells[kind.column(column).unwrap()].clone()
}

/// The number of made cells is the number of columns that need them, also for an object without fields.
#[test]
fn every_kind_fills_its_columns() {
    for kind in KINDS.iter() {
        let own = kind.columns.iter().filter(|c| !["name", "namespace", "age"].contains(&&*c.id)).count();
        for object in [json!({}), json!(null), json!({"spec": "x", "status": [1], "metadata": 5})] {
            let Cells::Built(cells) = &kind.cells else { panic!() };
            assert_eq!(cells(&object).len(), own, "{kind:?}");
            assert_eq!(kind.row(&object).cells.len(), kind.columns.len());
        }
        let has_namespace = kind.column("namespace").is_some();
        assert_eq!(has_namespace, kind.namespaced, "{kind:?}");
        for id in kind.search {
            assert!(kind.column(id).is_some(), "{kind:?} searches in {id}");
        }
    }
}

#[test]
fn pod() {
    let pod = |phase: &str, ready: bool, state: Value| {
        json!({
            "metadata": {
                "name": "web-1", "namespace": "prod", "uid": "u1", "creationTimestamp": "2024-01-01T00:00:00Z",
                "labels": {"app": "web"},
                "ownerReferences": [{"kind": "ReplicaSet", "name": "web", "uid": "r1", "apiVersion": "apps/v1"}],
            },
            "spec": {
                "nodeName": "n1",
                "containers": [{"name": "c", "ports": [{"containerPort": 80}, {"containerPort": 443}]}],
                "volumes": [{"persistentVolumeClaim": {"claimName": "data"}}, {"emptyDir": {}}],
            },
            "status": {
                "phase": phase,
                "conditions": [{"type": "Ready", "status": if ready { "True" } else { "False" }}],
                "containerStatuses": [{"name": "c", "ready": ready, "restartCount": 3, "state": state}],
            },
        })
    };
    let running = pod("Running", true, json!({"running": {"startedAt": "2024-01-01T00:00:00Z"}}));
    let (row, kind) = row("Pod", running.clone());
    let at = |id| &row.cells[kind.column(id).unwrap()];
    assert_eq!(at("age"), &Cell::Age(1_704_067_200));
    assert_eq!(at("restarts"), &Cell::int(3));
    assert_eq!(at("ports").plain(), "80, 443");
    assert_eq!(at("owners").plain(), "ReplicaSet");
    assert_eq!(at("status"), &Cell::Status("Running".into(), Tone::Ok));
    assert_eq!(at("warning"), &Cell::Empty);
    assert_eq!((&*row.owners[0], &*row.claims[0], &*row.labels[0]), ("r1", "data", "app=web"));
    assert!(row.matches("web-1") && row.matches("app=web") && row.matches("n1") && !row.matches("nope"));

    let mut meshed = running.clone();
    meshed["spec"]["initContainers"] = json!([{"name": "proxy", "restartPolicy": "Always"}, {"name": "setup"}]);
    meshed["status"]["initContainerStatuses"] = json!([{"name": "proxy", "restartCount": 4}, {"name": "setup", "restartCount": 100}]);
    assert_eq!(cell("Pod", meshed, "restarts"), Cell::int(7));

    let issue = |pod| cell("Pod", pod, "warning").plain();
    assert_eq!(issue(pod("Running", false, json!({"waiting": {"reason": "CrashLoopBackOff", "message": "back-off 5m0s"}}))), "c: CrashLoopBackOff: back-off 5m0s");
    assert_eq!(issue(pod("Failed", false, json!({"terminated": {"reason": "Error", "exitCode": 1}}))), "c: Error: exit code 1");
    let waits = json!({"status": {"phase": "Pending", "conditions": [{"type": "PodScheduled", "status": "False", "reason": "Unschedulable", "message": "0/3 nodes are available"}]}});
    assert_eq!(issue(waits), "Unschedulable: 0/3 nodes are available");
    assert_eq!(issue(json!({"status": {"phase": "Failed", "reason": "Evicted", "message": "low on memory"}})), "Evicted: low on memory");
    let done = pod("Succeeded", false, json!({"terminated": {"exitCode": 0}}));
    assert_eq!(cell("Pod", done, "warning"), Cell::Empty);

    let mut leaving = running;
    leaving["metadata"]["deletionTimestamp"] = json!("2024-01-01T00:00:00Z");
    assert_eq!(cell("Pod", leaving, "status"), Cell::Status("Terminating".into(), Tone::Terminated));
}

#[test]
fn secret_values_stay_out() {
    let (row, _) = row("Secret", json!({"metadata": {"name": "s"}, "type": "Opaque", "data": {"password": "aHVudGVyMg=="}}));
    let text = format!("{row:?}");
    assert!(text.contains("password") && !text.contains("aHVudGVyMg"));
}

#[test]
fn conditions_of_a_deployment() {
    let d = json!({"status": {"replicas": 3, "availableReplicas": 2, "conditions": [
        {"type": "Progressing", "status": "True", "lastTransitionTime": "2024-01-01T00:00:00Z"},
        {"type": "Available", "status": "True", "lastTransitionTime": "2024-01-02T00:00:00Z"},
        {"type": "ReplicaFailure", "status": "False"},
    ]}});
    assert_eq!(cell("Deployment", d.clone(), "replicas").plain(), "2/3");
    assert_eq!(cell("Deployment", d, "condition").plain(), "Available, Progressing");
}

#[test]
fn service_ports() {
    let s = json!({"spec": {"type": "LoadBalancer", "ports": [
        {"port": 80, "targetPort": 80, "protocol": "TCP"},
        {"port": 443, "targetPort": "https", "protocol": "TCP"},
        {"port": 53, "targetPort": 53, "nodePort": 30053, "protocol": "UDP"},
    ]}});
    assert_eq!(cell("Service", s.clone(), "port").plain(), "80/TCP, 443:https/TCP, 53:30053/UDP");
    assert_eq!(cell("Service", s, "status"), Cell::Status("Pending".into(), Tone::Warning));
}

#[test]
fn hpa_metrics() {
    let h = json!({
        "spec": {"metrics": [
            {"type": "Resource", "resource": {"name": "cpu", "target": {"averageUtilization": 80}}},
            {"type": "Pods", "pods": {"metric": {"name": "rps"}, "target": {"averageValue": "1k"}}},
        ]},
        "status": {"currentMetrics": [{"type": "Resource", "resource": {"name": "cpu", "current": {"averageUtilization": 35}}}]},
    });
    assert_eq!(cells::hpa_metrics(&h), ["35% / 80%", "unknown / 1k"]);
    assert_eq!(cell("HorizontalPodAutoscaler", h, "metrics").plain(), "35% / 80% +1 more...");
}

#[test]
fn impossible_schedule() {
    for (schedule, never) in [("0 0 31 2 *", true), ("0 0 29 2 *", false), ("@daily", false), ("* * * * *", false), ("", false), ("0 0 40 99 *", false)] {
        assert_eq!(cells::never_runs(schedule), never, "{schedule}");
    }
}

#[test]
fn the_state_of_a_route() {
    let state = |parents: Value| match cell("HTTPRoute", json!({"status": {"parents": parents}}), "status") {
        Cell::Status(text, tone) => (text.to_string(), tone),
        other => (other.plain(), Tone::Plain),
    };
    let condition = |kind: &str, status: &str, reason: &str| json!({"type": kind, "status": status, "reason": reason});
    let good = || json!({"conditions": [condition("Accepted", "True", "Accepted"), condition("ResolvedRefs", "True", "ResolvedRefs"), condition("example.com/Odd", "False", "Odd")]});
    let waits = || json!({"conditions": [condition("Accepted", "Unknown", "Pending")]});
    let bad = || json!({"conditions": [condition("Accepted", "True", "Accepted"), condition("ResolvedRefs", "False", "BackendNotFound")]});
    assert_eq!(state(json!([good()])), ("Accepted".into(), Tone::Ok));
    assert_eq!(state(json!([good(), waits()])), ("Pending".into(), Tone::Warning));
    assert_eq!(state(json!([waits(), good(), bad()])), ("BackendNotFound".into(), Tone::Error));
    assert_eq!(state(json!([{"conditions": [condition("Accepted", "True", ""), condition("PartiallyInvalid", "True", "UnsupportedValue")]}])), ("UnsupportedValue".into(), Tone::Error));
    assert_eq!(state(json!([{"conditions": [condition("Accepted", "True", ""), condition("PartiallyInvalid", "False", "")]}])), ("Accepted".into(), Tone::Ok));
    assert_eq!(state(json!([])), (String::new(), Tone::Plain));
}

#[test]
fn the_lists_of_the_gateway_api() {
    let texts = |kind: &str, object: Value| {
        let (row, kind) = row(kind, object);
        let shown = kind.columns.iter().zip(&row.cells).filter(|(c, _)| !["name", "namespace", "age"].contains(&&*c.id));
        (shown.map(|(_, cell)| cell.plain()).collect::<Vec<_>>().join(" | "), row.claims.iter().map(ToString::to_string).collect::<Vec<_>>())
    };
    let meta = json!({"name": "a", "namespace": "n"});
    let rules = json!([{"backendRefs": [{"name": "web", "port": 80, "weight": 1}, {"name": "api", "namespace": "m", "port": 81}]}, {"backendRefs": [{"name": "web", "port": 80}]}]);
    let (route, claims) = texts("HTTPRoute", json!({"metadata": meta, "spec": {
        "hostnames": ["a.b", "c.d"], "rules": rules,
        "parentRefs": [{"name": "gw", "sectionName": "x"}, {"name": "gw", "sectionName": "y"}, {"name": "gw", "kind": "ListenerSet", "namespace": "m"}, {"group": "", "kind": "Service", "name": "web"}],
    }, "status": {"parents": [{"parentRef": {"name": "old"}}]}}));
    assert_eq!(route, "a.b, c.d | gw, web | web:80, m/api:81 | ");
    let gateway = "gateway.networking.k8s.io/Gateway/n/gw";
    assert_eq!(claims, [gateway, gateway, "gateway.networking.k8s.io/ListenerSet/m/gw", "/Service/n/web"]);
    // The controller chooses the gateway.
    assert_eq!(texts("TCPRoute", json!({"metadata": meta, "spec": {"useDefaultGateways": "All"}, "status": {"parents": [{"parentRef": {"name": "gw"}}]}})), ("gw |  | ".into(), vec![gateway.into()]));
    assert_eq!(texts("ListenerSet", json!({"metadata": meta, "spec": {"parentRef": {"name": "gw"}, "listeners": [{}]}})), ("gw | 1 | ".into(), vec![gateway.into()]));
    assert_eq!(texts("Gateway", json!({"metadata": meta, "spec": {"gatewayClassName": "c", "listeners": [{}, {}]}, "status": {"addresses": [{"value": "1.2.3.4"}], "conditions": [{"type": "Programmed", "status": "True"}]}})).0, "c | 1.2.3.4 | 2 | Programmed");
    assert_eq!(texts("GatewayClass", json!({"spec": {"controllerName": "x/y", "description": "d"}})).0, "x/y | d | ");
    assert_eq!(texts("BackendTLSPolicy", json!({"spec": {"targetRefs": [{"group": "", "kind": "Service", "name": "web"}], "validation": {"hostname": "h"}}, "status": {"ancestors": [{"conditions": [{"type": "Accepted", "status": "True"}]}]}})).0, "Service/web | h | Accepted");
    assert_eq!(texts("ReferenceGrant", json!({"spec": {"from": [{"kind": "HTTPRoute", "namespace": "m"}], "to": [{"kind": "Service"}, {"kind": "Secret", "name": "s"}]}})).0, "m/HTTPRoute | Service, Secret/s");
}

#[test]
fn custom_kind() {
    let crd = json!({"metadata": {"name": "certs.example.io"}, "spec": {
        "group": "example.io", "scope": "Namespaced", "names": {"kind": "Cert", "plural": "certs"},
        "versions": [
            {"name": "v1alpha1", "served": true, "storage": false},
            {"name": "v1", "served": true, "storage": false, "additionalPrinterColumns": [
                {"name": "Ready", "jsonPath": ".status.ready"}, {"name": "Age", "jsonPath": ".metadata.creationTimestamp"},
            ]},
            {"name": "v2beta1", "served": false, "storage": true},
        ],
    }});
    let kind = Kind::custom(&crd).unwrap();
    assert_eq!(kind.api.api_version, "example.io/v1");
    assert_eq!(kind.columns.iter().map(|c| &*c.title).collect::<Vec<_>>(), ["Name", "Namespace", "Ready", "Age"]);
    let row = kind.row(&json!({"metadata": {"name": "a", "namespace": "b"}, "status": {"ready": true}}));
    assert_eq!(row.cells[2].plain(), "true");
    assert!(Kind::custom(&json!({})).is_none());
}

#[test]
fn a_resumed_job_runs() {
    let job = |status| json!({"status": {"startTime": "2026-01-01T00:00:00Z", "conditions": [{"type": "Suspended", "status": status}]}});
    assert_eq!(cells::job_status(&job("True")).plain(), "Suspended");
    assert_eq!(cells::job_status(&job("False")).plain(), "Running");
}

#[test]
fn taints_are_counted_and_listed() {
    let taints = |taints| cell("Node", json!({"spec": {"taints": taints}}), "taints");
    let two = taints(json!([
        {"key": "node-role.kubernetes.io/control-plane", "effect": "NoSchedule"},
        {"key": "team", "value": "ads", "effect": "NoExecute"},
    ]));
    assert_eq!(two, Cell::Count(["node-role.kubernetes.io/control-plane:NoSchedule".into(), "team=ads:NoExecute".into()].into()));
    let ten = taints(vec![json!({"key": "a", "effect": "NoSchedule"}); 10].into());
    // By the number, not by the text.
    assert_eq!((ten.plain(), two.compare(&ten)), ("10".into(), std::cmp::Ordering::Less));
    assert_eq!(cell("Node", json!({}), "taints").plain(), "0");
}
