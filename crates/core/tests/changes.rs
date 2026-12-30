//! Tests that change a cluster. They refuse every context except `kind-rens-test`:
//! `cargo test -p rens-core --test changes -- --ignored`
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "`clippy.toml` frees only the functions with `#[test]`")]

use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::StreamExt;
use kube::api::{Patch, PatchParams, PostParams};
use rens_core::actions::{names, Delete, NODE_SHELL_NAMESPACE, NodeShell, Target, unique_name};
use rens_core::apply;
use rens_core::cli::{self, Cli};
use rens_core::forward::{Forward, Wanted};
use rens_core::cluster::{Cluster, RUNTIME, connect};
use rens_core::edit;
use rens_core::helm::{self, Change, Helm, NewRepository, Release};
use rens_core::logs::{self, Source};
use rens_core::shell_env::Env;
use rens_core::menu::{Action, Debug};
use rens_core::prometheus::{Prometheus, Provider};
use rens_core::state::{ClusterPreferences, ClusterSettings, Preferences};
use rens_core::watch::{self, Items, Query};
use rens_core::Error;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const CONTEXT: &str = "kind-rens-test";

/// The only way for these tests to get a cluster. The file is not the one of the user, and the server is on this computer.
async fn test_cluster() -> (Cluster, Cli) {
    let path = rens_core::files::home().join(".cache/rens-test/kubeconfig");
    let entries = rens_core::kubeconfig::scan(&path).unwrap();
    assert!(matches!(&entries[..], [e] if e.context == CONTEXT && e.server.starts_with("https://127.0.0.1:")), "not the test cluster");
    let mut env: Env = std::env::vars().collect();
    // The repositories of the user must not change.
    let folder = rens_core::files::home().join(".cache/rens-test/helm");
    for (name, file) in [("HELM_REPOSITORY_CONFIG", "repositories.yaml"), ("HELM_REPOSITORY_CACHE", "cache"), ("HELM_CACHE_HOME", "cachehome")] {
        env.insert(name.into(), folder.join(file).display().to_string());
    }
    // Helm must not follow these to another cluster.
    env.insert("HELM_KUBECONTEXT".into(), "wrong".into());
    env.insert("HELM_NAMESPACE".into(), "wrong".into());
    let settings = ClusterSettings::default();
    let cluster = connect(&path, CONTEXT, &settings, &env, |_| ()).await.unwrap();
    assert!(cluster.version.starts_with('v'));
    let cli = Cli::new(&cluster.connection.kubeconfig(), &path, CONTEXT, &settings, &Preferences::default(), &env, &Default::default()).unwrap();
    (cluster, cli)
}

fn target(cluster: &Cluster, group: &str, kind: &str, namespace: Option<&str>, name: &str) -> Target {
    let kind = cluster.kind(group, kind).unwrap();
    Target { client: cluster.client.clone(), api: kind.api.clone(), namespace: namespace.map(Into::into), name: name.into(), uid: None }
}

/// An object from the text of the user.
async fn text(cluster: &Cluster, object: Value) -> apply::Wanted {
    apply::Wanted::find(&cluster.client, "default", object).await.unwrap()
}

async fn until(what: &str, target: &Target, test: impl Fn(&Value) -> bool) -> Value {
    let start = Instant::now();
    loop {
        let object = target.get().await.unwrap_or(Value::Null);
        if test(&object) {
            return object;
        }
        assert!(start.elapsed() < Duration::from_secs(40), "{what}: {object}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

fn containers(command: &str) -> Value {
    json!([{"name": "main", "image": "docker.io/library/busybox:1.37", "command": ["sh", "-c", command], "resources": {"requests": {"cpu": "10m"}}}])
}

#[test]
#[ignore = "changes the kind cluster rens-test"]
fn a_deployment_from_apply_to_delete() {
    RUNTIME.block_on(async {
        let (cluster, _) = test_cluster().await;
        let name = unique_name("live");
        let labels = json!({"app": name});
        let object = json!({"apiVersion": "apps/v1", "kind": "Deployment", "metadata": {"name": name, "namespace": "demo", "resourceVersion": "1"},
            "spec": {"replicas": 1, "selector": {"matchLabels": labels}, "template": {"metadata": {"labels": labels},
                "spec": {"terminationGracePeriodSeconds": 0, "containers": containers("sleep 600")}}}, "status": {"x": 1}});
        let made = text(&cluster, object.clone()).await.create().await.unwrap();
        assert_eq!(made["metadata"]["name"], name.as_str());
        let deployment = target(&cluster, "apps", "Deployment", Some("demo"), &name);
        assert_eq!(deployment.replicas().await.unwrap(), 1);
        deployment.scale(2).await.unwrap();
        until("scale", &deployment, |d| d["status"]["readyReplicas"] == 2).await;
        deployment.restart().await.unwrap();
        // The server refuses a change for another object with this name.
        let other = Target { uid: Some("00000000-0000-0000-0000-000000000000".into()), ..deployment.clone() };
        assert!(other.scale(5).await.is_err() && other.restart().await.is_err());
        until("restart", &deployment, |d| d["status"]["observedGeneration"] == 3 && d["status"]["updatedReplicas"] == 2).await;

        // An edit from the YAML text, while another client changes another field.
        let first = edit::without_managed_fields(deployment.get().await.unwrap());
        let yaml = edit::text(&first, false).unwrap().replace("replicas: 2", "replicas: 1");
        deployment.restart().await.unwrap();
        let save = edit::changes(&first, &edit::parse(&yaml).unwrap()).unwrap().unwrap();
        deployment.save(&first, &save).await.unwrap();
        let now = deployment.get().await.unwrap();
        assert_eq!((&now["spec"]["replicas"], &now["metadata"]["annotations"][edit::VERSION_ANNOTATION]), (&json!(1), &json!("v1")));

        deployment.delete(Delete::Normal).await.unwrap();
        until("delete", &deployment, Value::is_null).await;
        assert!(deployment.delete(Delete::Normal).await.is_err());
    });
}

/// It needs only an API server, without nodes.
#[test]
#[ignore = "changes the kind cluster rens-test"]
fn the_menu_knows_the_role() {
    RUNTIME.block_on(async {
        let (cluster, _) = test_cluster().await;
        let (name, rbac) = (unique_name("live"), "rbac.authorization.k8s.io");
        let map = target(&cluster, "", "ConfigMap", Some("demo"), &name);
        map.create(json!({})).await.unwrap();
        let role = target(&cluster, rbac, "Role", Some("demo"), &name);
        role.create(json!({"rules": [{"apiGroups": [""], "resources": ["configmaps"], "verbs": ["get", "list", "patch"]}]})).await.unwrap();
        let binding = target(&cluster, rbac, "RoleBinding", Some("demo"), &name);
        let who = json!([{"kind": "User", "name": name, "apiGroup": rbac}]);
        binding.create(json!({"roleRef": {"apiGroup": rbac, "kind": "Role", "name": name}, "subjects": who})).await.unwrap();

        // The same cluster for a user with this role.
        let mut config = kube::Config::from_custom_kubeconfig((*cluster.connection.kubeconfig()).clone(), &Default::default()).await.unwrap();
        config.auth_info.impersonate = Some(name.clone());
        let mut limited = cluster.refresh(&ClusterSettings::default(), None).await.unwrap();
        limited.client = kube::Client::try_from(config).unwrap();
        let object = map.get().await.unwrap();
        let mut ready = false;
        for _ in 0..50 {
            // The server needs a moment to see the new role.
            limited.ask_rights(&object).await;
            ready = limited.is_denied(&Action::Delete(Delete::Normal), &object);
            if ready {
                break;
            }
            limited.forget_rights();
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(ready && !limited.ask_rights(&object).await);
        cluster.ask_rights(&object).await;
        assert!(!cluster.is_denied(&Action::Delete(Delete::Normal), &object));
        for target in [map, role, binding] {
            target.delete(Delete::Normal).await.unwrap();
        }
    });
}

/// A user who may read the pods everywhere, but not the namespaces, sees all pods.
/// It needs only an API server, without nodes.
#[test]
#[ignore = "changes the kind cluster rens-test"]
fn a_role_for_one_kind_needs_no_namespaces() {
    RUNTIME.block_on(async {
        let (cluster, _) = test_cluster().await;
        let (name, rbac) = (unique_name("live"), "rbac.authorization.k8s.io");
        let role = target(&cluster, rbac, "ClusterRole", None, &name);
        role.create(json!({"rules": [{"apiGroups": [""], "resources": ["pods"], "verbs": ["get", "list", "watch"]}]})).await.unwrap();
        let bound = target(&cluster, rbac, "ClusterRoleBinding", None, &name);
        bound.create(json!({"roleRef": {"apiGroup": rbac, "kind": "ClusterRole", "name": name}, "subjects": [{"kind": "User", "name": name, "apiGroup": rbac}]})).await.unwrap();
        let mut config = kube::Config::from_custom_kubeconfig((*cluster.connection.kubeconfig()).clone(), &Default::default()).await.unwrap();
        config.auth_info.impersonate = Some(name.clone());
        let settings = ClusterSettings::default();
        let mut limited = cluster.refresh(&settings, None).await.unwrap();
        limited.client = kube::Client::try_from(config).unwrap();
        for _ in 0..50 {
            // The server needs a moment to see the new role.
            if let Ok(new) = limited.refresh(&settings, None).await {
                limited = new;
            }
            if limited.kinds.len() == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert_eq!((limited.kinds.len(), limited.namespaces.len()), (1, 0));
        let pods = limited.kind("", "Pod").unwrap().clone();
        // The app asks with the known namespaces when the user chose none.
        let rows = limited.rows(pods.clone(), limited.query(&pods, &limited.namespaces).unwrap()).await.unwrap();
        assert!(rows.iter().any(|row| row.namespace.as_deref() == Some("kube-system")));
        for target in [role, bound] {
            target.delete(Delete::Normal).await.unwrap();
        }
    });
}

/// A user who has rights only in the namespace of Prometheus. It needs the chart `prometheus-community/prometheus` in `monitoring`.
#[test]
#[ignore = "changes the kind cluster rens-test"]
fn a_limited_role_finds_prometheus() {
    RUNTIME.block_on(async {
        let (cluster, _) = test_cluster().await;
        let (name, rbac) = (unique_name("live"), "rbac.authorization.k8s.io");
        let who = json!([{"kind": "User", "name": name, "apiGroup": rbac}]);
        let mut config = kube::Config::from_custom_kubeconfig((*cluster.connection.kubeconfig()).clone(), &Default::default()).await.unwrap();
        config.auth_info.impersonate = Some(name.clone());
        let settings = ClusterSettings { accessible_namespaces: vec!["demo".into(), "monitoring".into()], ..Default::default() };
        let mut limited = cluster.refresh(&ClusterSettings::default(), None).await.unwrap();
        limited.client = kube::Client::try_from(config).unwrap();
        // The server needs a moment to see the new role, so each search is a new one.
        let (mut results, mut made) = (Vec::new(), Vec::new());
        for (resource, verb) in [("services", "list"), ("services/proxy", "create")] {
            let own = format!("{name}-{verb}");
            let role = target(&cluster, rbac, "Role", Some("monitoring"), &own);
            role.create(json!({"rules": [{"apiGroups": [""], "resources": [resource], "verbs": [verb]}]})).await.unwrap();
            let binding = target(&cluster, rbac, "RoleBinding", Some("monitoring"), &own);
            binding.create(json!({"roleRef": {"apiGroup": rbac, "kind": "Role", "name": own}, "subjects": who})).await.unwrap();
            made.extend([role, binding]);
            let mut result = Err(String::new());
            for _ in 0..50 {
                if let Ok(new) = limited.refresh(&settings, None).await {
                    limited = new;
                }
                let source = Prometheus::new(limited.client.clone(), ClusterPreferences::default());
                source.look_in(&limited);
                result = source.provider().await.map_err(|error| error.to_string());
                let is_done = if verb == "list" { result.as_ref().is_err_and(|text| text.contains("does not work")) } else { result.is_ok() };
                if is_done {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            results.push(result);
        }
        for one in made {
            one.delete(Delete::Normal).await.unwrap();
        }
        println!("{results:?}");
        assert!(results[0].as_ref().is_err_and(|text| text.starts_with("Prometheus monitoring/prometheus-server does not work") && text.contains("services/proxy")));
        assert_eq!(results[1], Ok(Provider::Helm));
    });
}

/// A user who may list the namespaces, but read objects only in two of them, and watch nothing.
/// It needs only an API server, without nodes.
#[test]
#[ignore = "changes the kind cluster rens-test"]
fn a_limited_role_sees_only_its_own() {
    RUNTIME.block_on(async {
        let (cluster, _) = test_cluster().await;
        let (name, rbac) = (unique_name("live"), "rbac.authorization.k8s.io");
        let who = json!([{"kind": "User", "name": name, "apiGroup": rbac}]);
        let own = target(&cluster, "", "Namespace", None, &name);
        own.create(json!({})).await.unwrap();
        let everywhere = target(&cluster, rbac, "ClusterRole", None, &name);
        everywhere.create(json!({"rules": [{"apiGroups": ["", "batch"], "resources": ["namespaces", "events", "jobs", "cronjobs"], "verbs": ["get", "list"]}]})).await.unwrap();
        let bound = target(&cluster, rbac, "ClusterRoleBinding", None, &name);
        bound.create(json!({"roleRef": {"apiGroup": rbac, "kind": "ClusterRole", "name": name}, "subjects": who})).await.unwrap();
        let mut made = vec![everywhere, bound];
        let maps = json!({"apiGroups": [""], "resources": ["configmaps"], "verbs": ["get", "list"]});
        let secrets = json!({"apiGroups": [""], "resources": ["secrets"], "verbs": ["get"]});
        let widgets = json!({"apiGroups": ["example.com"], "resources": ["widgets"], "verbs": ["get", "list"]});
        for (namespace, rules) in [("demo", json!([maps, secrets, widgets])), (&*name, json!([maps]))] {
            let role = target(&cluster, rbac, "Role", Some(namespace), &name);
            role.create(json!({ "rules": rules })).await.unwrap();
            let binding = target(&cluster, rbac, "RoleBinding", Some(namespace), &name);
            binding.create(json!({"roleRef": {"apiGroup": rbac, "kind": "Role", "name": name}, "subjects": who})).await.unwrap();
            made.extend([role, binding]);
        }

        let mut config = kube::Config::from_custom_kubeconfig((*cluster.connection.kubeconfig()).clone(), &Default::default()).await.unwrap();
        config.auth_info.impersonate = Some(name.clone());
        let settings = ClusterSettings::default();
        let mut limited = cluster.refresh(&settings, None).await.unwrap();
        limited.client = kube::Client::try_from(config).unwrap();
        for _ in 0..50 {
            // The server needs a moment to see the new roles.
            if let Ok(new) = limited.refresh(&settings, None).await {
                limited = new;
            }
            if limited.namespaces.len() == 2 && limited.custom.len() == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(limited.namespaces, ["demo", &name]);
        assert!(!limited.namespaces_are_fixed && !limited.shows("kube-system") && cluster.shows("kube-system"));
        assert_eq!(limited.kinds.iter().map(|k| &*k.api.kind).collect::<Vec<_>>(), ["Job", "CronJob", "ConfigMap", "Namespace", "Event"]);
        // The role allows these kinds in the whole cluster, but only their own pages show the other namespaces.
        for (group, kind) in [("", "Event"), ("batch", "Job"), ("batch", "CronJob")] {
            let kind = limited.kind(group, kind).unwrap();
            assert_eq!(limited.own_query(kind, &[]).unwrap().namespaces, ["demo", &name]);
            assert!(limited.query(kind, &[]).unwrap().namespaces.is_empty() && limited.shows_in(&kind.api, "kube-system"));
        }

        // The custom resource shows without the right to read its CRD.
        assert_eq!(limited.custom.iter().map(|c| c.crd_name()).collect::<Vec<_>>(), ["widgets.example.com"]);
        let widgets = limited.custom_kind(&limited.custom[0]).await.unwrap();
        assert_eq!(widgets.columns.iter().map(|c| &*c.id).collect::<Vec<_>>(), ["name", "namespace", "status", "age"]);
        assert_eq!(limited.query(&widgets, &[]).unwrap().namespaces, ["demo"]);

        let maps = limited.kind("", "ConfigMap").unwrap().clone();
        assert!(limited.query(&maps, &["kube-system".into()]).is_none());
        assert!(!limited.may_create(&maps, &limited.namespaces).await && cluster.may_create(&maps, &[]).await);

        // A secret opens by its name, although its list is not allowed.
        assert!(limited.kind("", "Secret").is_none());
        let secrets = limited.api("v1", "Secret").unwrap().clone();
        let mut open = watch::object(limited.client.clone(), secrets, Some("demo".into()), "web-secret".into());
        assert!(open.updates.next().await.unwrap().unwrap().is_some());

        // A change comes without the right to watch.
        let mut rows = limited.list(maps.clone(), limited.query(&maps, &[]).unwrap());
        let (mut items, mut polled) = (Items::default(), false);
        while !polled {
            let update = rows.next().await;
            polled = matches!(update, watch::Update::Polled);
            items.apply(update).unwrap();
        }
        target(&cluster, "", "ConfigMap", Some(&name), "new").create(json!({})).await.unwrap();
        let change = async {
            while !items.iter().any(|row| &*row.name == "new") {
                items.apply(rows.next().await).unwrap();
            }
        };
        tokio::time::timeout(Duration::from_secs(25), change).await.unwrap();

        for target in made.into_iter().chain([own]) {
            target.delete(Delete::Normal).await.unwrap();
        }
    });
}

/// It needs only an API server, without nodes.
#[test]
#[ignore = "changes the kind cluster rens-test"]
fn an_apply_changes_only_what_the_text_says() {
    RUNTIME.block_on(async {
        let (cluster, _) = test_cluster().await;
        // The fields that `kubectl apply` made have another owner than those that Rens made.
        for made_by_kubectl in [false, true] {
            let name = unique_name("live");
            let map = target(&cluster, "", "ConfigMap", Some("demo"), &name);
            let object = |data: Value, labels: Value| json!({"apiVersion": "v1", "kind": "ConfigMap", "metadata": {"name": name, "namespace": "demo", "labels": labels}, "data": data});
            let mut first = object(json!({"a": "1", "b": "1"}), json!({"old": "1"}));
            if made_by_kubectl {
                first["metadata"]["annotations"] = json!({"kubectl.kubernetes.io/last-applied-configuration": first.to_string()});
                let maps = watch::api(&cluster.client, &map.api, Some("demo"));
                let params = PostParams { field_manager: Some("kubectl-client-side-apply".into()), ..Default::default() };
                maps.create(&params, &serde_json::from_value(first.clone()).unwrap()).await.unwrap();
            } else {
                let new = text(&cluster, first.clone()).await;
                assert_eq!((new.plan().await.unwrap().before, map.get().await.is_err()), (Value::Null, true));
                new.create().await.unwrap();
                assert!(matches!(new.create().await, Err(Error::Conflict(_))));
            }
            // Somebody else adds a key and changes one of ours.
            let maps = watch::api(&cluster.client, &map.api, Some("demo"));
            let params = PatchParams { field_manager: Some("other".into()), ..Default::default() };
            maps.patch(&name, &params, &Patch::Merge(json!({"data": {"b": "2", "c": "2"}}))).await.unwrap();

            let new = text(&cluster, object(json!({"a": "3", "b": "3"}), json!({}))).await;
            let plan = new.plan().await.unwrap();
            assert_eq!(plan.before["data"], json!({"a": "1", "b": "2", "c": "2"}));
            assert_eq!(plan.after["data"], json!({"a": "3", "b": "3", "c": "2"}));
            assert!(matches!(&plan.taken[..], [one] if one.starts_with("data.b ") && one.contains("other")), "{:?}", plan.taken);
            assert_eq!((&plan.before["metadata"]["labels"], &plan.after["metadata"]["labels"], &plan.removed), (&json!({"old": "1"}), &json!({}), &vec![]));
            assert_eq!(map.get().await.unwrap(), plan.before);

            let mut other = plan.before.clone();
            other["metadata"]["uid"] = "other".into();
            assert!(matches!(new.apply(&other).await, Err(Error::Conflict(_))));
            // Somebody changes a value after the user saw the plan.
            maps.patch(&name, &params, &Patch::Merge(json!({"data": {"c": "3"}}))).await.unwrap();
            assert!(matches!(new.apply(&plan.before).await, Err(Error::Conflict(_))));
            maps.patch(&name, &params, &Patch::Merge(json!({"data": {"c": "2"}}))).await.unwrap();
            new.apply(&plan.before).await.unwrap();
            let now = map.get().await.unwrap();
            assert_eq!((&now["data"], &now["metadata"]["labels"]), (&plan.after["data"], &Value::Null));
            let last = now["metadata"]["annotations"]["kubectl.kubernetes.io/last-applied-configuration"].as_str();
            assert_eq!(last.map(|text| serde_json::from_str::<Value>(text).unwrap()["data"]["a"].clone()), made_by_kubectl.then(|| "3".into()));

            // The same text again changes nothing.
            let plan = new.plan().await.unwrap();
            assert_eq!((&plan.taken, &plan.removed, &plan.after["data"]), (&vec![], &vec![], &now["data"]));

            let mut wrong = object(json!({"a": "3"}), json!({}));
            wrong["dataa"] = json!({});
            let wrong = text(&cluster, wrong).await;
            assert!(wrong.plan().await.unwrap_err().to_string().contains("dataa"));
            assert!(wrong.apply(&now).await.unwrap_err().to_string().contains("dataa"));
            map.delete(Delete::Normal).await.unwrap();
            assert!(matches!(new.apply(&now).await, Err(Error::Gone(_))));
        }
        // The editor shows a save before it makes it, and a field that the server does not know is an error.
        let name = unique_name("live");
        let map = target(&cluster, "", "ConfigMap", Some("demo"), &name);
        map.create(json!({"data": {"a": "1"}})).await.unwrap();
        let first = map.get().await.unwrap();
        let changed = |field: &str| {
            let mut now = first.clone();
            now[field] = json!({"a": "2"});
            edit::changes(&first, &now).unwrap().unwrap()
        };
        let (before, after) = map.preview(&first, &changed("data")).await.unwrap();
        assert_eq!((&before["data"]["a"], &after["data"]["a"], &map.get().await.unwrap()["data"]["a"]), (&json!("1"), &json!("2"), &json!("1")));
        for error in [map.preview(&first, &changed("dataa")).await.unwrap_err(), map.save(&first, &changed("dataa")).await.unwrap_err()] {
            assert!(error.to_string().contains("dataa"), "{error}");
        }
        map.save(&first, &changed("data")).await.unwrap();
        map.delete(Delete::Normal).await.unwrap();

        let find = async |object: Value| apply::Wanted::find(&cluster.client, "demo", object).await;
        assert!(find(json!({"apiVersion": "v2", "kind": "Pod"})).await.is_err() && find(json!({"kind": "Pod"})).await.is_err());
        let named = find(json!({"apiVersion": "v1", "kind": "ConfigMap", "metadata": {"generateName": "live-", "uid": "x"}})).await.unwrap().create().await.unwrap();
        assert!(named["metadata"]["name"].as_str().unwrap().len() > 5 && named["metadata"]["namespace"] == "demo");
        target(&cluster, "", "ConfigMap", Some("demo"), named["metadata"]["name"].as_str().unwrap()).delete(Delete::Normal).await.unwrap();
        let class = find(json!({"apiVersion": "scheduling.k8s.io/v1", "kind": "PriorityClass", "metadata": {"name": "x", "namespace": "demo"}, "value": 1})).await.unwrap();
        assert_eq!((&class.namespace, class.title()), (&None, "PriorityClass x".into()));
        assert_eq!(class.plan().await.unwrap().after["value"], 1);
    });
}

#[test]
#[ignore = "changes the kind cluster rens-test"]
fn a_forward_of_a_service_goes_on_with_a_new_pod() {
    RUNTIME.block_on(async {
        let (cluster, _) = test_cluster().await;
        let name = unique_name("live");
        let labels = json!({"app": name});
        let script = "while true; do printf \"HTTP/1.0 200 OK\\r\\n\\r\\n$HOSTNAME\" | nc -l -p 8080; done";
        let mut containers = containers(script);
        containers[0]["ports"] = json!([{"name": "http", "containerPort": 8080}]);
        for object in [
            json!({"apiVersion": "apps/v1", "kind": "Deployment", "metadata": {"name": name, "namespace": "demo"},
                "spec": {"replicas": 1, "selector": {"matchLabels": labels}, "template": {"metadata": {"labels": labels},
                    "spec": {"terminationGracePeriodSeconds": 0, "containers": containers}}}}),
            json!({"apiVersion": "v1", "kind": "Service", "metadata": {"name": name, "namespace": "demo"},
                "spec": {"selector": labels, "ports": [{"port": 80, "targetPort": "http"}]}}),
        ] {
            text(&cluster, object).await.create().await.unwrap();
        }
        let deployment = target(&cluster, "apps", "Deployment", Some("demo"), &name);
        until("start", &deployment, |d| d["status"]["readyReplicas"] == 1).await;

        let wanted = Wanted { namespace: "demo".into(), kind: "Service".into(), name: name.clone(), port: 80, local: 0, addresses: "127.0.0.1".into() };
        let mut forward = Forward::start(cluster.connection.clone(), wanted).await.unwrap().unwrap();
        // The name of the pod that answers. A pod that starts or stops gives no answer.
        let ask = async |port: u16, old: &str| {
            let start = Instant::now();
            loop {
                let mut answer = String::new();
                if let Ok(mut stream) = tokio::net::TcpStream::connect(("127.0.0.1", port)).await {
                    _ = stream.write_all(b"GET / HTTP/1.0\r\n\r\n").await;
                    _ = tokio::time::timeout(Duration::from_secs(5), stream.read_to_string(&mut answer)).await;
                }
                if let Some((_, pod)) = answer.split_once("\r\n\r\n").filter(|(_, pod)| pod.starts_with(&name) && *pod != old) {
                    return pod.to_owned();
                }
                assert!(start.elapsed() < Duration::from_secs(40), "no answer: {answer}");
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        };
        let first = ask(forward.port, "").await;
        target(&cluster, "", "Pod", Some("demo"), &first).delete(Delete::Force).await.unwrap();
        assert_ne!(ask(forward.port, &first).await, first);
        assert!(forward.is_running());

        for (group, kind) in [("apps", "Deployment"), ("", "Service")] {
            target(&cluster, group, kind, Some("demo"), &name).delete(Delete::Normal).await.unwrap();
        }
    });
}

#[test]
#[ignore = "changes the kind cluster rens-test"]
fn a_pod_with_logs_resize_and_forward() {
    RUNTIME.block_on(async {
        let (cluster, cli) = test_cluster().await;
        let name = unique_name("live");
        let script = "for i in 1 2 3; do echo old $i; done; (while true; do echo tick; sleep 1; done) & while true; do printf 'HTTP/1.0 200 OK\\r\\n\\r\\nhello' | nc -l -p 8080; done";
        text(&cluster, json!({"apiVersion": "v1", "kind": "Pod", "metadata": {"name": name, "namespace": "demo", "finalizers": ["example.com/hold"]},
            "spec": {"containers": containers(script)}})).await.create().await.unwrap();
        let pod = target(&cluster, "", "Pod", Some("demo"), &name);
        until("start", &pod, |p| p["status"]["containerStatuses"][0]["ready"] == true).await;

        let source = Source { pod: name.clone(), container: "main".into() };
        let mut log = logs::follow(cluster.client.clone(), "demo", vec![source.clone()], 500, false);
        let (mut lines, mut loaded) = (logs::Log::default(), false);
        let ticks = |lines: &logs::Log| lines.iter().filter(|l| &*l.text == "tick").count();
        while !loaded || ticks(&lines) < 4 {
            match tokio::time::timeout(Duration::from_secs(20), log.updates.next()).await.unwrap().unwrap() {
                logs::Update::Lines(new) => _ = lines.merge(new),
                logs::Update::Loaded => loaded = true,
                logs::Update::Failed(_, text) => panic!("{text}"),
            }
        }
        let old: Vec<_> = lines.iter().map(|l| &*l.text).filter(|t| t.starts_with("old")).collect();
        assert_eq!(old, ["old 1", "old 2", "old 3"]);
        let file = std::env::temp_dir().join(&name);
        // The log of a running container has an end when it is not followed.
        logs::save(cluster.client.clone(), "demo", &[source], false, true, &file).await.unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        std::fs::remove_file(&file).unwrap();
        assert!(text.lines().next().unwrap().ends_with("Z old 1"), "{text}");

        let first = pod.get().await.unwrap();
        let mut now = first.clone();
        now["spec"]["containers"][0]["resources"]["requests"]["cpu"] = "20m".into();
        pod.save(&first, &edit::changes(&first, &now).unwrap().unwrap()).await.unwrap();
        assert_eq!(pod.get().await.unwrap()["spec"]["containers"][0]["resources"]["requests"]["cpu"], "20m");
        // The server refuses to remove this one. It must not look like a success.
        let first = pod.get().await.unwrap();
        let mut now = first.clone();
        now["spec"]["containers"][0].as_object_mut().unwrap().remove("resources");
        let error = pod.save(&first, &edit::changes(&first, &now).unwrap().unwrap()).await.unwrap_err().to_string();
        assert!(error.contains("cannot be removed"), "{error}");
        // The same for the resources of the whole pod.
        let mut now = first.clone();
        now["spec"]["resources"] = json!({"requests": {"cpu": "50m"}});
        pod.save(&first, &edit::changes(&first, &now).unwrap().unwrap()).await.unwrap();
        let second = pod.get().await.unwrap();
        assert_eq!(second["spec"]["resources"]["requests"]["cpu"], "50m");
        let mut now = second.clone();
        now["spec"].as_object_mut().unwrap().remove("resources");
        let error = pod.save(&second, &edit::changes(&second, &now).unwrap().unwrap()).await.unwrap_err().to_string();
        assert!(error.contains("cannot be removed"), "{error}");

        let wanted = |local| Wanted { namespace: "demo".into(), kind: "Pod".into(), name: name.clone(), port: 8080, local, addresses: "127.0.0.1".into() };
        let mut forward = Forward::start(cluster.connection.clone(), wanted(0)).await.unwrap().unwrap();
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", forward.port)).await.unwrap();
        stream.write_all(b"GET / HTTP/1.0\r\n\r\n").await.unwrap();
        let mut answer = vec![0; 200];
        let n = tokio::time::timeout(Duration::from_secs(10), stream.read(&mut answer)).await.unwrap().unwrap();
        assert!(String::from_utf8_lossy(&answer[..n]).starts_with("HTTP/1.0 200"), "{answer:?}");
        assert!(forward.is_running());
        let port = forward.port;
        let busy = Forward::start(cluster.connection.clone(), wanted(port)).await;
        assert!(busy.is_err_and(|e| e.to_string().contains("unable to")));
        let mut old = Forward::with_kubectl(&cli, &wanted(0)).await.unwrap();
        assert!(old.is_running() && old.is_kubectl());
        drop(forward);
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(tokio::net::TcpStream::connect(("127.0.0.1", port)).await.is_err());

        assert_eq!(Delete::modes(&pod.get().await.unwrap()), [Delete::Normal, Delete::Force]);
        pod.delete(Delete::Force).await.unwrap();
        let held = until("finalizer", &pod, |p| p["metadata"]["deletionTimestamp"].is_string()).await;
        assert_eq!(Delete::modes(&held), [Delete::Finalize]);
        pod.delete(Delete::Finalize).await.unwrap();
        until("force", &pod, Value::is_null).await;
    });
}

#[test]
#[ignore = "changes the kind cluster rens-test"]
fn a_debug_container_stops_and_the_app_goes_on() {
    RUNTIME.block_on(async {
        let (cluster, cli) = test_cluster().await;
        let name = unique_name("live");
        text(&cluster, json!({"apiVersion": "v1", "kind": "Pod", "metadata": {"name": name, "namespace": "demo"},
            "spec": {"terminationGracePeriodSeconds": 0, "containers": containers("trap 'exit 1' HUP; while true; do sleep 1; done")}})).await.create().await.unwrap();
        let pod = target(&cluster, "", "Pod", Some("demo"), &name);
        until("start", &pod, |p| p["status"]["containerStatuses"][0]["ready"] == true).await;
        let debug = Debug { name: unique_name("debugger"), image: "docker.io/library/busybox:1.37".into(), target: "main".into(), ..Debug::default() };
        cli.debug(&pod, &debug).await.unwrap();
        cli.stop_debug(&pod, &debug.name).await.unwrap();
        // The script sends its last signal after 2 seconds.
        tokio::time::sleep(Duration::from_secs(4)).await;
        let status = pod.get().await.unwrap()["status"].clone();
        assert!(status["ephemeralContainerStatuses"][0]["state"]["terminated"].is_object(), "{status}");
        assert!(status["containerStatuses"][0]["state"]["running"].is_object() && status["containerStatuses"][0]["restartCount"] == 0, "{status}");
        pod.delete(Delete::Force).await.unwrap();
        until("end", &pod, Value::is_null).await;
    });
}

#[test]
#[ignore = "changes the kind cluster rens-test"]
fn cron_job_and_node() {
    RUNTIME.block_on(async {
        let (cluster, _) = test_cluster().await;
        let name = unique_name("live");
        text(&cluster, json!({"apiVersion": "batch/v1", "kind": "CronJob", "metadata": {"name": name, "namespace": "demo"}, "spec": {"schedule": "0 0 1 1 *",
            "jobTemplate": {"spec": {"template": {"spec": {"restartPolicy": "Never", "containers": containers("true")}}}}}})).await.create().await.unwrap();
        let cron = target(&cluster, "batch", "CronJob", Some("demo"), &name);
        cron.suspend(true).await.unwrap();
        assert_eq!(cron.get().await.unwrap()["spec"]["suspend"], true);
        cron.suspend(false).await.unwrap();
        let job = format!("{name}-m");
        cron.trigger(&job).await.unwrap();
        let job = target(&cluster, "batch", "Job", Some("demo"), &job);
        until("job", &job, |j| j["status"]["succeeded"] == 1).await;
        cron.delete(Delete::Normal).await.unwrap();
        // The job belongs to the cron job, so it goes with it.
        until("jobs of the cron job", &job, Value::is_null).await;

        let node = target(&cluster, "", "Node", None, "rens-test-control-plane");
        node.cordon(true).await.unwrap();
        assert_eq!(node.get().await.unwrap()["spec"]["unschedulable"], true);
        node.cordon(false).await.unwrap();
        assert_ne!(node.get().await.unwrap()["spec"]["unschedulable"], true);
        let shell = NodeShell::start(&node, ["docker.io/library/busybox:1.37", ""], "").await.unwrap();
        let pod = target(&cluster, "", "Pod", Some(NODE_SHELL_NAMESPACE), &shell.name);
        assert_eq!(pod.get().await.unwrap()["status"]["phase"], "Running");
        drop(shell);
        tokio::task::spawn_blocking(cli::finish).await.unwrap();
        until("node shell", &pod, Value::is_null).await;
    });
}

#[test]
#[ignore = "changes the kind cluster rens-test"]
fn only_one_of_many_applies_at_the_same_time_wins() {
    RUNTIME.block_on(async {
        let (cluster, _) = test_cluster().await;
        let name = unique_name("live");
        let object = |value: String| json!({"apiVersion": "v1", "kind": "ConfigMap", "metadata": {"name": name, "namespace": "demo"}, "data": {"k": value}});
        text(&cluster, object("first".into())).await.create().await.unwrap();
        let map = target(&cluster, "", "ConfigMap", Some("demo"), &name);
        for round in 0..5 {
            // All users saw the same object.
            let seen = map.get().await.unwrap();
            let texts = futures::future::join_all((0..8).map(|n| text(&cluster, object(format!("{round}-{n}"))))).await;
            let answers = futures::future::join_all(texts.iter().map(|text| text.apply(&seen))).await;
            assert!(answers.iter().all(|answer| matches!(answer, Ok(_) | Err(Error::Conflict(_)))), "{answers:?}");
            let made: Vec<_> = answers.iter().flatten().collect();
            assert_eq!(made.len(), 1, "round {round}");
            assert_eq!(map.get().await.unwrap()["data"], made[0]["data"]);
        }
        map.delete(Delete::Normal).await.unwrap();
    });
}

/// The last revision of a release, when it is as `test` wants it.
async fn release(cluster: &Cluster, name: &str, test: impl Fn(&Release) -> bool) -> Option<Arc<Release>> {
    let query = Query { labels: helm::RELEASES.into(), page: 25, ..Query::default() };
    let mut list = cluster.follow(cluster.kind("", "Secret").unwrap().clone(), query, |object| Release::read("Secret", object));
    let mut items = Items::default();
    let wait = async {
        loop {
            items.apply(list.next().await).unwrap();
            if let Some(release) = helm::latest(items.iter()).into_iter().find(|r| &*r.name == name && test(r)) {
                return release;
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(20), wait).await.ok()
}

#[test]
#[ignore = "changes the kind cluster rens-test and needs helm"]
fn a_release_from_install_to_uninstall() {
    RUNTIME.block_on(async {
        let (cluster, cli) = test_cluster().await;
        let tool = Helm::new(Arc::new(cli), true).unwrap();
        let name = unique_name("live");
        let chart = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/chart");
        let details = async |release: &Release| helm::details(target(&cluster, "", &release.kind, release.namespace.as_deref(), &release.object)).await.unwrap();

        // Helm reads YAML 1.1, so each of these texts is another value without quotes.
        let own = json!({"on": "on", "n": "n", "y": "y", "012": "012", "a": ["1e3", "null", "~", "1.10", "0x1F", "0o14", "1_000", "2020-01-01", "12:30:45", "=", "<<", ".inf", "true", "", " x ", "a: b", "# c", "- d", "0b1", "+1", "off"],
            "lines": "one\n  two\n\n", "tab": "a\tb", "remove": null, "number": 1.5, "big": 12345678, "flag": true, "empty": {}, "list": []});
        let change = Change { name: name.clone(), namespace: "demo".into(), chart: chart.into(), version: "1.0.0".into(), values: edit::text(&own, true).unwrap(), force: false };
        let (made, log) = tool.install(change.clone()).await.unwrap();
        assert_eq!(made, name);
        assert!(log.contains("The text is hello."), "{log}");
        assert!(tool.install(change.clone()).await.unwrap_err().to_string().contains("in use"));
        let first = release(&cluster, &name, |_| true).await.unwrap();
        assert_eq!((first.revision, &*first.chart, &*first.version, &*first.app_version, &*first.status), (1, "small", "1.0.0", "1.10", "deployed"));
        let loaded = details(&first).await;
        assert_eq!(loaded.own, own);
        assert_eq!((&loaded.all["text"], loaded.all.get("remove"), loaded.notes.trim()), (&json!("hello"), None, "The text is hello."));
        assert_eq!(loaded.resources.unwrap()[0].name.to_string(), format!("{name}-small"));

        // The text of all values gives only the ones of the user, so a later chart keeps its own defaults. An empty text removes them.
        let values = helm::overrides(&loaded.defaults, &loaded.own, &edit::text(&loaded.all, true).unwrap()).unwrap();
        tool.upgrade(Change { values, force: true, ..change.clone() }, "Secret").await.unwrap();
        let second = release(&cluster, &name, |r| r.revision == 2 && &*r.status == "deployed").await.unwrap();
        let second = details(&second).await;
        assert_eq!((second.own, second.all), (own.clone(), loaded.all));
        tool.upgrade(Change { values: String::new(), ..change.clone() }, "Secret").await.unwrap();
        let third = release(&cluster, &name, |r| r.revision == 3).await.unwrap();
        assert!(details(&third).await.own.as_object().is_none_or(|o| o.is_empty()));
        assert!(tool.upgrade(Change { values: "a: [".into(), ..change.clone() }, "Secret").await.unwrap_err().to_string().contains("yaml"));

        let history = tool.history(&name, "demo", "Secret").await.unwrap();
        assert_eq!(history.iter().map(|r| r.revision).collect::<Vec<_>>(), [3, 2, 1]);
        assert_eq!((&*history[2].chart, &*history[2].app_version, &*history[2].status), ("small-1.0.0", "1.10", "superseded"));
        tool.rollback(&name, "demo", 1, "Secret").await.unwrap();
        let fourth = release(&cluster, &name, |r| r.revision == 4 && &*r.status == "deployed").await.unwrap();
        assert_eq!(details(&fourth).await.own, own);

        // Nobody waits for this one, as after a closed tab, and Helm finishes it.
        let slow = tool.clone();
        let task = rens_core::actions::run(async move { slow.upgrade(Change { values: "wait: 4".into(), ..change }, "Secret").await });
        drop(task);
        drop(tool);
        assert!(release(&cluster, &name, |r| r.revision == 5 && &*r.status == "pending-upgrade").await.is_some());
        assert!(release(&cluster, &name, |r| r.revision == 5 && &*r.status == "deployed").await.is_some());

        let (_, cli) = test_cluster().await;
        let tool = Helm::new(Arc::new(cli), true).unwrap();
        tool.uninstall(&name, "demo", "Secret").await.unwrap();
        assert!(tool.uninstall(&name, "demo", "Secret").await.unwrap_err().to_string().contains("not found"));
    });
}

#[test]
#[ignore = "changes the Helm repositories of the test cluster and needs the internet"]
fn repositories_and_charts() {
    RUNTIME.block_on(async {
        let (_, cli) = test_cluster().await;
        let tool = Helm::new(Arc::new(cli), true).unwrap();
        let names = async || tool.repositories().await.unwrap().into_iter().map(|r| r.name).collect::<Vec<_>>();
        assert!(names().await.contains(&"metrics-server".to_owned()));
        let new = NewRepository { name: "live-test".into(), url: "https://kubernetes-sigs.github.io/metrics-server/".into(), username: "someone".into(), password: "not a secret".into(), ..NewRepository::default() };
        tool.add_repository(new).await.unwrap();
        assert!(names().await.contains(&"live-test".to_owned()));
        let bad = NewRepository { name: "live-bad".into(), url: "https://127.0.0.1:1/".into(), ..NewRepository::default() };
        assert!(tool.add_repository(bad).await.is_err());

        let (charts, problems) = tool.charts().await.unwrap();
        assert!(problems.is_empty(), "{problems:?}");
        assert!(charts.iter().any(|c| &*c.repository == "prometheus-community" && c.newest.name == "kube-prometheus-stack"));
        let versions = tool.versions(None, "metrics-server").await.unwrap();
        assert!(versions.iter().any(|(r, _)| &**r == "live-test") && versions.iter().any(|(r, _)| &**r == "metrics-server"));
        assert!(versions.windows(2).all(|w| helm::order(&w[0].1.version, &w[1].1.version).is_ge()));
        let newest = &versions[0].1.version;
        assert!(tool.show("readme", "metrics-server/metrics-server", newest).await.unwrap().contains("# Kubernetes Metrics Server"));
        assert!(tool.show("values", "metrics-server/metrics-server", newest).await.unwrap().contains("# "));
        assert!(tool.show("values", "metrics-server/none", newest).await.is_err());
        tool.remove_repository("live-test").await.unwrap();
        assert!(!names().await.contains(&"live-test".to_owned()));
    });
}

#[test]
#[ignore = "changes the kind cluster rens-test"]
fn new_objects_and_subjects() {
    RUNTIME.block_on(async {
        let (cluster, _) = test_cluster().await;
        let name = unique_name("live");
        const RBAC: &str = "rbac.authorization.k8s.io";
        let account = target(&cluster, "", "ServiceAccount", Some("demo"), &name);
        account.create(json!({})).await.unwrap();
        assert!(account.create(json!({})).await.is_err());
        let all = names(&cluster.client, &account.api, &Query::default()).await.unwrap();
        assert!(all.contains(&(Some("demo".into()), name.clone())));

        let binding = target(&cluster, RBAC, "RoleBinding", Some("demo"), &name);
        let user = |name: &str| json!({"kind": "User", "name": name, "apiGroup": RBAC});
        let role = json!({"apiGroup": RBAC, "kind": "ClusterRole", "name": "view"});
        binding.create(json!({"roleRef": role, "subjects": [user("a"), user("b")]})).await.unwrap();
        let first = binding.get().await.unwrap();
        binding.set_subjects(&first, &[user("b")]).await.unwrap();
        assert_eq!(binding.get().await.unwrap()["subjects"], json!([user("b")]));
        // `first` is old now, so this change must not remove the work of somebody else.
        assert!(binding.set_subjects(&first, &[]).await.is_err());
        for target in [account, binding] {
            target.delete(Delete::Normal).await.unwrap();
        }
    });
}

#[test]
#[ignore = "needs the kind cluster rens-test"]
fn streams_go_on_after_a_lost_connection() {
    RUNTIME.block_on(async {
        let ((cluster, _), (other, _)) = futures::join!(test_cluster(), test_cluster());
        let name = unique_name("rens-link");
        let pod = target(&other, "", "Pod", Some("default"), &name);
        let script = "i=0; while true; do i=$((i+1)); echo $i; sleep 0.3; done";
        let body = json!({"apiVersion": "v1", "kind": "Pod", "metadata": {"name": name, "namespace": "default"},
            "spec": {"terminationGracePeriodSeconds": 0, "containers": [{"name": "a", "image": "docker.io/library/busybox:1.37", "command": ["sh", "-c", script]}]}});
        pod.create(body).await.unwrap();
        until("the pod runs", &pod, |p| p["status"]["phase"] == "Running").await;
        let source = Source { pod: name.clone(), container: "a".into() };
        let mut log = logs::follow(cluster.client.clone(), "default", vec![source], 100, false);
        let mut rows = cluster.list(cluster.kind("", "ConfigMap").unwrap().clone(), Query { namespaces: vec!["default".into()], ..Query::default() });
        while !matches!(rows.next().await, watch::Update::Reset(..)) {}
        let mut numbers: Vec<u32> = Vec::new();
        let mut read = async |least: usize| {
            while numbers.len() < least {
                match tokio::time::timeout(Duration::from_secs(20), log.updates.next()).await.unwrap() {
                    Some(logs::Update::Lines(lines)) => numbers.extend(lines.iter().map(|l| l.text.trim().parse::<u32>().unwrap())),
                    Some(_) => {}
                    None => panic!("the log ended"),
                }
            }
            numbers.clone()
        };
        read(3).await;

        cluster.connection.close();
        assert!(cluster.connection.check().await.is_err());
        // The list must learn of this later.
        let map = target(&other, "", "ConfigMap", Some("default"), &name);
        map.create(json!({"apiVersion": "v1", "kind": "ConfigMap", "metadata": {"name": name, "namespace": "default"}})).await.unwrap();
        tokio::time::sleep(Duration::from_secs(2)).await;
        cluster.connection.restore().await.unwrap();

        let found = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                match rows.next().await {
                    watch::Update::Change(rows, _) | watch::Update::Reset(_, rows) if rows.iter().any(|r| *r.name == *name) => return,
                    watch::Update::Failed(_, error, _) => panic!("{error}"),
                    _ => {}
                }
            }
        });
        found.await.unwrap();
        let all = read(20).await;
        futures::join!(pod.delete(Delete::Force), map.delete(Delete::Normal)).0.unwrap();
        assert!(all.windows(2).all(|w| w[1] == w[0] + 1), "lines are lost or doubled: {all:?}");
    });
}

#[test]
#[ignore = "changes the kind cluster rens-test"]
fn nobody_changes_the_object_of_somebody_else() {
    RUNTIME.block_on(async {
        let (cluster, _) = test_cluster().await;
        let name = unique_name("rens-two");
        let map = target(&cluster, "", "ConfigMap", Some("default"), &name);
        let body = || json!({"data": {"a": "1", "b": "1"}, "metadata": {"finalizers": ["example.com/hold"]}});
        map.create(body()).await.unwrap();
        let old = map.get().await.unwrap();
        let seen = Target { uid: Some(old["metadata"]["uid"].as_str().unwrap().into()), ..map.clone() };

        // Values: another key can change at the same time, and the same key cannot.
        let value = |key: &str, seen: &str, new: &str| (key.to_owned(), Some(seen.to_owned()), new.to_owned());
        map.set_data(&[value("b", "1", "2")]).await.unwrap();
        seen.set_data(&[value("a", "1", "2")]).await.unwrap();
        assert!(matches!(seen.set_data(&[value("b", "1", "3")]).await, Err(rens_core::Error::Conflict(_))));
        assert_eq!(map.get().await.unwrap()["data"], json!({"a": "2", "b": "2"}));

        // Two writers at once: the server refuses many old versions, and each save must still succeed.
        let editor = async {
            for n in 0..20 {
                let first = map.get().await.unwrap();
                let mut mine = first.clone();
                mine["data"]["editor"] = n.to_string().into();
                map.save(&first, &edit::changes(&first, &mine).unwrap().unwrap()).await.unwrap();
            }
        };
        let field = async {
            for n in 0..20 {
                let old = (n > 0).then(|| (n - 1).to_string());
                seen.set_data(&[("field".into(), old, n.to_string())]).await.unwrap();
            }
        };
        futures::join!(editor, field);
        assert_eq!(map.get().await.unwrap()["data"], json!({"a": "2", "b": "2", "editor": "19", "field": "19"}));

        // Somebody removes a key that was empty. It must not come back.
        map.set_data(&[("empty".into(), None, String::new())]).await.unwrap();
        let first = map.get().await.unwrap();
        let mut without = first.clone();
        without["data"].as_object_mut().unwrap().remove("empty");
        map.save(&first, &edit::changes(&first, &without).unwrap().unwrap()).await.unwrap();
        assert!(matches!(seen.set_data(&[value("empty", "", "new")]).await, Err(rens_core::Error::Conflict(_))));

        // An object with the same name and another uid.
        map.delete(Delete::Normal).await.unwrap();
        map.delete(Delete::Finalize).await.unwrap();
        until("the first one is gone", &map, Value::is_null).await;
        map.create(body()).await.unwrap();
        assert!(seen.get().await.is_err());
        for how in [Delete::Normal, Delete::Finalize] {
            assert!(seen.delete(how).await.is_err(), "{how:?}");
        }
        let new = map.get().await.unwrap();
        assert!(new["metadata"]["deletionTimestamp"].is_null() && new["metadata"]["finalizers"][0] == "example.com/hold");
        let seen = Target { uid: Some(new["metadata"]["uid"].as_str().unwrap().into()), ..map.clone() };
        seen.delete(Delete::Normal).await.unwrap();
        seen.delete(Delete::Finalize).await.unwrap();
        until("the second one is gone", &map, Value::is_null).await;

        // Another client adds a container before the one that the user edits.
        let labels = json!({"app": name});
        let deployment = target(&cluster, "apps", "Deployment", Some("default"), &name);
        deployment.create(json!({"spec": {"replicas": 0, "selector": {"matchLabels": labels}, "template": {"metadata": {"labels": labels}, "spec": {"containers": containers("sleep 1")}}}})).await.unwrap();
        let first = deployment.get().await.unwrap();
        let mut other = first.clone();
        other["spec"]["template"]["spec"]["containers"] = json!([{"name": "sidecar", "image": "sidecar:1"}, first["spec"]["template"]["spec"]["containers"][0]]);
        deployment.save(&first, &edit::changes(&first, &other).unwrap().unwrap()).await.unwrap();
        let mut mine = first.clone();
        mine["spec"]["template"]["spec"]["containers"][0]["image"] = "web:2".into();
        let save = edit::changes(&first, &mine).unwrap().unwrap();
        let error = deployment.save(&first, &save).await.unwrap_err();
        assert!(matches!(&error, rens_core::Error::Conflict(text) if text.contains("spec.template.spec.containers")), "{error}");
        let now = deployment.get().await.unwrap();
        assert_eq!(now["spec"]["template"]["spec"]["containers"][0]["image"], "sidecar:1");
        // The user looks at the new object and saves again.
        let (merged, lost) = edit::merge(&first, &now, &mine);
        assert!(lost.is_empty(), "{lost:?}");
        deployment.save(&now, &edit::changes(&now, &merged).unwrap().unwrap()).await.unwrap();
        let images = deployment.get().await.unwrap()["spec"]["template"]["spec"]["containers"].as_array().unwrap().iter().map(|c| c["image"].clone()).collect::<Vec<_>>();
        assert_eq!(images, ["sidecar:1", "web:2"]);
        deployment.delete(Delete::Normal).await.unwrap();
    });
}
