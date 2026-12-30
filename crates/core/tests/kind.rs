//! Checks against a real API server. They use only the context `kind-rens-test` of a kubeconfig of their own:
//! `cargo test -p rens-core --test kind -- --ignored`
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "`clippy.toml` frees only the functions with `#[test]`")]

use std::path::PathBuf;
use std::time::Duration;

use futures::StreamExt;
use rens_core::cluster::{Cluster, RUNTIME, connect};
use rens_core::kinds::KINDS;
use rens_core::prometheus::{Prometheus, Provider, Range, Scope};
use rens_core::shell_env::Env;
use rens_core::state::{ClusterPreferences, ClusterSettings, PrometheusProvider, PrometheusService};
use rens_core::watch::{self, Query, Update};

const CONTEXT: &str = "kind-rens-test";

fn kubeconfig() -> PathBuf {
    rens_core::files::home().join(".cache/rens-test/kubeconfig")
}

async fn cluster(settings: &ClusterSettings) -> Cluster {
    connect(&kubeconfig(), CONTEXT, settings, &Env::new(), |_| ()).await.unwrap()
}

async fn soon<T>(work: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(20), work).await.expect("no answer in 20 s")
}

#[test]
#[ignore = "needs the kind cluster rens-test"]
fn connects_and_lists_every_kind() {
    RUNTIME.block_on(async {
        let cluster = cluster(&ClusterSettings::default()).await;
        assert!(cluster.admin && !cluster.namespaces_are_fixed);
        assert!(cluster.namespaces.iter().any(|n| n == "kube-system"));
        assert!(cluster.kinds.len() > 35, "{}", cluster.kinds.len());
        let missing: Vec<_> = KINDS.iter().filter(|k| cluster.kind(&k.api.group, &k.api.kind).is_none()).map(|k| &k.api.kind).collect();
        println!("version {}, kinds {}, missing {missing:?}", cluster.version, cluster.kinds.len());
        let lists = cluster.kinds.iter().map(|kind| {
            let mut list = cluster.list(kind.clone(), Query::default());
            async move {
                loop {
                    match soon(list.next()).await {
                        // The rows of a page.
                        Update::Change(..) => {}
                        Update::Reset(None, rows) => {
                            assert!(rows.iter().all(|r| r.cells.len() == kind.columns.len()), "{kind:?}");
                            break (kind.clone(), rows);
                        }
                        Update::Failed(_, e, _) => panic!("{kind:?}: {e}"),
                        _ => panic!("{kind:?}: no list"),
                    }
                }
            }
        });
        let counts = futures::future::join_all(lists).await;
        // `fixtures.yaml` makes one object of each kind, so an empty list means that a kind is broken.
        let empty: Vec<_> = counts.iter().filter(|(_, rows)| rows.is_empty()).map(|(kind, _)| &kind.api.kind).collect();
        assert!(empty.is_empty(), "apply tests/fixtures.yaml, no rows for {empty:?}");
        let panels = counts.iter().filter_map(|(kind, rows)| rows.first().map(|row| (kind, row))).map(|(kind, row)| {
            let namespace = row.namespace.as_deref().map(Into::into);
            let mut open = watch::object(cluster.client.clone(), kind.api.clone(), namespace, row.name.to_string());
            async move {
                let object = soon(open.updates.next()).await.unwrap().unwrap().unwrap();
                let details = rens_core::details::of(&object);
                // The common part shows the name. A kind with a panel of its own shows more than an unknown kind.
                let mut unknown = object;
                unknown["kind"] = "NoSuchKind".into();
                (kind.api.kind.clone(), details.len() > rens_core::details::of(&unknown).len())
            }
        });
        let bare: Vec<_> = futures::future::join_all(panels).await.into_iter().filter(|(_, more)| !more).map(|(kind, _)| kind).collect();
        println!("kinds with only the common panel: {bare:?}");
        assert!(bare.is_empty(), "{bare:?}");
    });
}

#[test]
#[ignore = "needs the kind cluster rens-test"]
fn lists_by_namespace_and_follows_one_object() {
    RUNTIME.block_on(async {
        let settings = ClusterSettings { accessible_namespaces: vec!["kube-system".into(), "default".into()], ..Default::default() };
        let cluster = cluster(&settings).await;
        assert!(cluster.namespaces_are_fixed);
        let pods = cluster.kind("", "Pod").unwrap().clone();
        let query = Query { namespaces: cluster.namespaces.clone(), ..Default::default() };
        let mut list = cluster.list(pods.clone(), query);
        let mut found = Vec::new();
        let mut resets = 0;
        while resets < 2 {
            match soon(list.next()).await {
                Update::Change(..) => {}
                Update::Reset(Some(_), rows) => {
                    found.extend(rows);
                    resets += 1;
                }
                _ => panic!("no list of a namespace"),
            }
        }
        let pod = found.iter().find(|r| r.name.starts_with("etcd")).unwrap();
        let mut open = watch::object(cluster.client.clone(), pods.api.clone(), pod.namespace.as_deref().map(Into::into), pod.name.to_string());
        let object = soon(open.updates.next()).await.unwrap().unwrap().unwrap();
        assert_eq!((object["kind"].as_str(), object["metadata"]["name"].as_str()), (Some("Pod"), Some(&*pod.name)));
        assert!(!rens_core::details::of(&object).is_empty());
        let mut gone = watch::object(cluster.client, pods.api.clone(), Some("default".into()), "no-such-pod".into());
        assert!(soon(gone.updates.next()).await.unwrap().unwrap().is_none());
    });
}

/// Needs metrics-server and the chart `prometheus-community/prometheus` in the namespace `monitoring`.
#[test]
#[ignore = "needs the kind cluster rens-test"]
fn prometheus_accepts_every_query() {
    RUNTIME.block_on(async {
        let cluster = cluster(&ClusterSettings::default()).await;
        let with = |provider: &str, service: &str| {
            Prometheus::new(cluster.client.clone(), ClusterPreferences {
                prometheus_provider: (!provider.is_empty()).then(|| PrometheusProvider { kind: provider.into() }),
                prometheus: (!service.is_empty()).then(|| PrometheusService { namespace: "monitoring".into(), service: service.into(), port: 80, ..Default::default() }),
                // The node exporter does not see the root disk of a kind node.
                filesystem_mountpoints: "/var".into(),
                ..Default::default()
            })
        };
        let window = Range::default().window(jiff::Timestamp::now().as_second());
        let found = with("", "");
        assert_eq!(found.provider().await.unwrap(), Provider::Helm);
        let nodes = found.ask(&Scope::Nodes, &["cpuUsage", "memoryUsage", "fsUsage", "memoryCapacity"], window).await.unwrap();
        for (name, series) in &nodes {
            assert_eq!(series[0].labels["node"], "rens-test-control-plane", "{name}");
            assert!(series[0].points.last().is_some_and(|(_, v)| *v > 0.), "{name}");
        }
        assert!(with("lens", "").provider().await.is_err());

        let (name, namespace) = (|n: &str| n.to_owned(), "demo".to_owned());
        let pods = |selector| Scope::Pods { pods: "web-.*".into(), namespace: "demo".into(), selector };
        let cluster_names = "memoryUsage workloadMemoryUsage memoryRequests memoryLimits memoryCapacity memoryAllocatableCapacity cpuUsage cpuRequests cpuLimits cpuCapacity cpuAllocatableCapacity podUsage podCapacity podAllocatableCapacity fsSize fsUsage";
        let pod_names = "cpuUsage cpuRequests cpuLimits memoryUsage memoryRequests memoryLimits fsUsage fsWrites fsReads networkReceive networkTransmit";
        let cases = [
            (Scope::Cluster(Vec::new()), cluster_names),
            (Scope::Cluster(vec![name("rens-test-control-plane"), name("x")]), cluster_names),
            (Scope::Nodes, cluster_names),
            (pods(""), pod_names),
            (pods("pod, container, namespace"), pod_names),
            (Scope::Claim { name: name("data"), namespace: namespace.clone() }, "diskUsage diskCapacity"),
            (Scope::Ingress { name: name("site"), namespace }, "bytesSentSuccess bytesSentFailure requestDurationSeconds responseDurationSeconds"),
        ];
        for provider in Provider::ALL {
            let prometheus = with(provider.id(), "prometheus-server");
            let asked = cases.iter().flat_map(|(scope, names)| names.split(' ').map(move |name| (scope, name)));
            let answers = asked.map(|(scope, name)| {
                let prometheus = &prometheus;
                async move { (name, prometheus.ask(scope, &[name], window).await.unwrap_or_else(|e| panic!("{provider:?} {scope:?} {name}: {e}"))) }
            });
            let answers = futures::future::join_all(answers).await;
            let full = answers.iter().filter(|(name, a)| a.get(name).is_some_and(|s| s.iter().any(|s| !s.points.is_empty()))).count();
            println!("{provider:?}: {full} of {} queries have numbers", answers.len());
        }

        let usage = rens_core::usage::pods(&cluster.client, &[], &[]).await.unwrap();
        assert!(usage.values().any(|u| u.memory > 1e6), "{usage:?}");
        assert!(rens_core::usage::nodes(&cluster.client).await.unwrap().values().all(|u| u.cpu > 0.));
    });
}

#[test]
#[ignore = "needs the kind cluster rens-test"]
fn pages_and_rows_have_the_same_objects() {
    RUNTIME.block_on(async {
        let cluster = cluster(&ClusterSettings::default()).await;
        let kind = cluster.kind("", "Pod").unwrap().clone();
        let mut list = cluster.list(kind.clone(), Query { page: 5, ..Query::default() });
        let mut early = std::collections::HashSet::new();
        let all = loop {
            match soon(list.next()).await {
                Update::Change(rows, _) => early.extend(rows.iter().map(|r| r.uid.clone())),
                Update::Reset(None, rows) => break rows,
                Update::Failed(_, e, _) => panic!("{e}"),
                _ => panic!("no list"),
            }
        };
        assert!(!early.is_empty() && early.iter().all(|uid| all.iter().any(|r| r.uid == *uid)));
        // The other tests make and delete pods, but not in this namespace.
        let namespaces = vec!["local-path-storage".to_owned(), "no-such-namespace".to_owned()];
        let rows = soon(cluster.rows(kind, Query { namespaces, ..Query::default() })).await.unwrap();
        assert!(!rows.is_empty());
        assert_eq!(rows.len(), all.iter().filter(|r| r.namespace.as_deref() == Some("local-path-storage")).count());
    });
}
