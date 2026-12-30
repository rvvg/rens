//! Connects to a cluster and finds what the user may see in it.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use k8s_openapi::api::authorization::v1::ResourceAttributes;
use k8s_openapi::api::core::v1::Namespace;
use k8s_openapi::apiextensions_apiserver::pkg::apis::apiextensions::v1::CustomResourceDefinition;
pub use kube::api::ApiResource;
use kube::api::{DynamicObject, ListParams, PartialObjectMeta};
use kube::discovery::{Discovery, Scope, verbs};
use kube::{Api, Client, ResourceExt};

use crate::access::{Access, Check, WAIT, may};
use crate::connection::Connection;
use crate::kinds::{KINDS, Kind, Menu};
use crate::rights::Rights;
use crate::shared::Watches;
use crate::shell_env::Env;
use crate::state::ClusterSettings;
use crate::watch::Query;
use crate::{Error, Result};

/// Network work runs here, away from the thread that draws.
#[expect(clippy::expect_used, reason = "without threads or sockets at start-up nothing in the app can work")]
pub static RUNTIME: LazyLock<tokio::runtime::Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .thread_name("rens-net")
        .enable_all()
        .build()
        .expect("the system refused to start threads")
});

#[derive(Clone)]
pub struct Cluster {
    pub client: Client,
    pub version: String,
    /// May create anything in `kube-system`.
    pub admin: bool,
    /// The namespaces with something to see. Empty when Rens does not know any.
    pub namespaces: Vec<String>,
    /// The namespaces come from the settings or the context, not from the cluster.
    pub namespaces_are_fixed: bool,
    /// The kinds the cluster serves and the user may list, in the order of the sidebar. `all_kinds` has the others too.
    pub kinds: Vec<Arc<Kind>>,
    /// Custom resources by group. Their columns are known only after `custom_kind`.
    pub custom: Vec<CustomResource>,
    pub connection: Connection,
    pub watches: Watches,
    pub(crate) access: Access,
    /// All that the cluster has, also what the role does not allow.
    pub(crate) served: Arc<Served>,
    /// The questions about the rights. `None` when there are none.
    pub(crate) check: Option<Arc<tokio::sync::Mutex<Check>>>,
    /// The kinds that the user may not list, but whose objects can be open one by one.
    pub(crate) single: Vec<ApiResource>,
    /// `false` when the user does not want such questions.
    pub(crate) asks_rights: bool,
    pub(crate) rights: Arc<Rights>,
}

/// What the cluster has, without a look at the rights.
#[derive(Default)]
pub(crate) struct Served {
    kinds: Vec<Arc<Kind>>,
    custom: Vec<CustomResource>,
    namespaces: Vec<String>,
    /// The namespace of the context, when nobody tells the names. Rens uses it only when the rights are by namespace.
    guess: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CustomResource {
    pub api: ApiResource,
    pub namespaced: bool,
}

impl CustomResource {
    pub fn crd_name(&self) -> String {
        format!("{}.{}", self.api.plural, self.api.group)
    }
}

/// `progress` gets short texts for the connection screen.
pub async fn connect(path: &Path, context: &str, settings: &ClusterSettings, env: &Env, progress: impl Fn(&str)) -> Result<Cluster> {
    let connection = Connection::open(path, context, settings, env, &progress).await?;
    let client = connection.client();

    progress("Connecting to the API server ...");
    let version = timed(client.apiserver_version()).await?.git_version;

    progress("Checking permissions ...");
    let watches = Watches::of(connection.span.clone());
    load(client, connection, watches, version, settings, None, false).await
}

/// Reads what the cluster has and what the user may do.
/// With `strict` a part that does not answer is an error, and all answers are there at the end.
/// Without it that part stays empty, so the user can connect, and `Cluster::check` brings the late answers.
/// `focus` is the kind that the user looks at.
async fn load(client: Client, connection: Connection, watches: Watches, version: String, settings: &ClusterSettings, focus: Option<&ApiResource>, strict: bool) -> Result<Cluster> {
    let context_namespace = &*connection.namespace;
    let namespaces = async {
        if !settings.accessible_namespaces.is_empty() {
            return Ok((settings.accessible_namespaces.clone(), true));
        }
        let list = timed(Api::<PartialObjectMeta<Namespace>>::all(client.clone()).list_metadata(&ListParams::default())).await;
        Ok(match optional(list, strict)? {
            Some(list) => (list.iter().map(ResourceExt::name_any).collect(), false),
            // `default` here means that the context names no namespace.
            None if context_namespace != "default" => (vec![context_namespace.to_owned()], true),
            None => (Vec::new(), true),
        })
    };
    let all = ListParams::default();
    let crds = Api::<PartialObjectMeta<CustomResourceDefinition>>::all(client.clone());
    let (admin, (namespaces, namespaces_are_fixed), discovery, crds) = tokio::try_join!(
        may_create_all(&client, strict),
        namespaces,
        discover(&client),
        async { optional(timed(crds.list_metadata(&all)).await, strict) },
    )?;
    let crds = crds.map(|list| list.iter().map(ResourceExt::name_any).collect());
    let (kinds, custom) = served(&discovery, crds.as_ref());
    let asks_rights = !settings.preferences.skip_namespace_authorization_check;
    // Many users who may not list the namespaces have a role in this one.
    let guess = namespaces.is_empty().then(|| context_namespace.to_owned());
    let mut check = None;
    if asks_rights {
        let names = guess.iter().chain(&namespaces).cloned().collect();
        // The user named these, so they stay.
        let named = settings.accessible_namespaces.iter().cloned().collect::<BTreeSet<_>>();
        let all: Vec<_> = kinds.iter().map(|k| (k.api.clone(), k.namespaced)).chain(custom.iter().map(|c| (c.api.clone(), c.namespaced))).collect();
        check = Check::start(&client, &connection, names, named, &all, strict).await?;
    }
    if let Some(check) = &mut check {
        if strict {
            check.run(focus, None).await?;
        } else {
            // What has no answer by then comes with `Cluster::check`.
            _ = tokio::time::timeout(WAIT, check.run(focus, None)).await;
        }
        check.strict = false;
    }
    let access = check.as_ref().map(Check::access).unwrap_or_default();
    let cluster = Cluster {
        client,
        version,
        admin,
        namespaces: Vec::new(),
        namespaces_are_fixed,
        kinds: Vec::new(),
        custom: Vec::new(),
        connection,
        watches,
        access: Access::default(),
        served: Arc::new(Served { kinds, custom, namespaces, guess }),
        check: check.map(|check| Arc::new(tokio::sync::Mutex::new(check))),
        single: Vec::new(),
        asks_rights,
        rights: Arc::default(),
    };
    Ok(cluster.with(access))
}

/// `None` when the user may not read this, and without `strict` after each error.
pub(crate) fn optional<T>(answer: Result<T>, strict: bool) -> Result<Option<T>> {
    match answer {
        Ok(answer) => Ok(Some(answer)),
        Err(error) if strict && !matches!(error, Error::Forbidden(_)) => Err(error),
        Err(_) => Ok(None),
    }
}

/// The API server answers these requests at once, so a slow one means a dead connection.
pub(crate) async fn timed<T>(request: impl Future<Output = kube::Result<T>>) -> Result<T> {
    match tokio::time::timeout(Duration::from_secs(30), request).await {
        Ok(answer) => Ok(answer?),
        Err(_) => Err(Error::Kube("the API server did not answer in 30 s".into())),
    }
}

async fn discover(client: &Client) -> Result<Discovery> {
    // Servers before 1.26 do not know the aggregated form.
    match timed(Discovery::new(client.clone()).run_aggregated()).await {
        Ok(found) if found.has_group("") => Ok(found),
        _ => timed(Discovery::new(client.clone()).run()).await,
    }
}

async fn may_create_all(client: &Client, strict: bool) -> Result<bool> {
    let attributes = ResourceAttributes {
        namespace: Some("kube-system".into()),
        resource: Some("*".into()),
        verb: Some("create".into()),
        ..Default::default()
    };
    Ok(optional(may(client, attributes).await, strict)?.flatten().unwrap_or_default())
}

/// The groups of Kubernetes itself and of the metrics servers. Other groups with the end `.k8s.io` can come from a CRD.
const BUILT_IN: [&str; 26] = [
    "", "apps", "autoscaling", "batch", "extensions", "policy", "admissionregistration.k8s.io", "apiextensions.k8s.io", "apiregistration.k8s.io", "authentication.k8s.io",
    "authorization.k8s.io", "certificates.k8s.io", "coordination.k8s.io", "discovery.k8s.io", "events.k8s.io", "flowcontrol.apiserver.k8s.io", "internal.apiserver.k8s.io",
    "networking.k8s.io", "node.k8s.io", "rbac.authorization.k8s.io", "resource.k8s.io", "scheduling.k8s.io", "storage.k8s.io", "storagemigration.k8s.io", "metrics.k8s.io", "custom.metrics.k8s.io",
];

/// The kinds that the cluster serves, and its custom resources. Without the names of the CRDs each group that is not of Kubernetes counts as custom.
fn served(discovery: &Discovery, crds: Option<&HashSet<String>>) -> (Vec<Arc<Kind>>, Vec<CustomResource>) {
    let kinds = KINDS
        .iter()
        .filter_map(|kind| {
            let group = discovery.get(&kind.api.group)?;
            // The version Rens is written for, or the newest one the cluster has.
            let versions = std::iter::once(&*kind.api.version).chain(group.versions());
            let api = versions.flat_map(|v| group.versioned_resources(v)).map(|(api, _)| api).find(|api| api.kind == kind.api.kind)?;
            Some(if api == kind.api { kind.clone() } else { Arc::new(kind.with_api(api)) })
        })
        .collect();
    let mut found = HashMap::new();
    for group in discovery.groups() {
        for (api, capabilities) in group.resources_by_stability() {
            let custom = CustomResource { namespaced: capabilities.scope == Scope::Namespaced, api };
            let name = custom.crd_name();
            if crds.map_or_else(|| !BUILT_IN.contains(&&*custom.api.group) && capabilities.supports_operation(verbs::LIST), |crds| crds.contains(&name)) {
                found.insert(name, custom);
            }
        }
    }
    let mut custom: Vec<_> = found.into_values().collect();
    custom.sort_by(|a, b| (&a.api.group, &a.api.kind).cmp(&(&b.api.group, &b.api.kind)));
    (kinds, custom)
}

impl Cluster {
    /// The cluster as it is now, through the same connection.
    /// `focus` is the kind that the user looks at.
    pub async fn refresh(&self, settings: &ClusterSettings, focus: Option<&ApiResource>) -> Result<Self> {
        let version = timed(self.client.apiserver_version()).await?.git_version;
        let new = load(self.client.clone(), self.connection.clone(), self.watches.clone(), version, settings, focus, true).await?;
        Ok(Self { rights: Arc::new(self.rights.renewed()), ..new })
    }

    /// The same cluster with what `access` allows.
    fn with(&self, access: Access) -> Self {
        let served = &self.served;
        let single = served.kinds.iter().map(|k| &k.api).chain(served.custom.iter().map(|c| &c.api)).filter(|api| !access.may_list(api) && access.may_get(api));
        let mut new = Self {
            kinds: served.kinds.iter().filter(|kind| access.may_list(&kind.api)).cloned().collect(),
            custom: served.custom.iter().filter(|custom| access.may_list(&custom.api)).cloned().collect(),
            single: single.cloned().collect(),
            access,
            ..self.clone()
        };
        new.namespaces = new.all_namespaces();
        new.namespaces.retain(|name| new.access.shows(name));
        new
    }

    /// Goes on with the questions about the rights for a second, and returns the cluster with the new answers. `None` when nothing is left to ask.
    /// `focus` is the kind that the user looks at. The questions about it come first.
    pub async fn check(&self, focus: Option<&ApiResource>) -> Option<Self> {
        let mut check = self.check.as_ref()?.lock().await;
        if !check.is_needed(focus) {
            return None;
        }
        let second = Duration::from_secs(1);
        // Without `strict` there are no errors.
        if !check.run(focus, Some(tokio::time::Instant::now() + second)).await.unwrap_or_default() {
            // The app connects again. Until then each question fails at once.
            tokio::time::sleep(second).await;
        }
        Some(self.with(check.access()))
    }

    /// How many namespaces are checked, and how many there are. `None` when Rens knows all that the role allows.
    pub fn checking(&self) -> Option<(usize, usize)> {
        self.access.checking()
    }

    /// The API of a kind that the cluster has, also when the role does not allow it.
    pub fn served(&self, group: &str, kind: &str) -> Option<&ApiResource> {
        let all = self.served.kinds.iter().map(|k| &k.api).chain(self.served.custom.iter().map(|c| &c.api));
        all.into_iter().find(|api| api.group == group && api.kind == kind)
    }

    /// The kinds that the cluster has, also those that the role does not allow.
    pub fn all_kinds(&self) -> &[Arc<Kind>] {
        &self.served.kinds
    }

    /// The same for the custom resources.
    pub fn all_custom(&self) -> &[CustomResource] {
        &self.served.custom
    }

    pub fn may_list(&self, api: &ApiResource) -> bool {
        self.access.may_list(api)
    }

    /// Whether the role allows the kind nowhere. `false` while Rens cannot tell yet.
    pub fn is_refused(&self, api: &ApiResource) -> bool {
        self.access.is_refused(api)
    }

    /// Why the user may not list the kind. The questions about the rights have only a yes or a no, so this asks for the list itself.
    pub async fn refusal(&self, api: &ApiResource, namespace: Option<&str>) -> Result<String> {
        let is_namespaced = self.served.kinds.iter().any(|k| k.namespaced && k.api == *api) || self.served.custom.iter().any(|c| c.namespaced && c.api == *api);
        let objects: Api<DynamicObject> = match namespace.filter(|_| is_namespaced) {
            Some(namespace) => Api::namespaced_with(self.client.clone(), namespace, api),
            None => Api::all_with(self.client.clone(), api),
        };
        match timed(objects.list_metadata(&ListParams::default().limit(1))).await {
            Err(Error::Forbidden(text)) => Ok(text),
            Err(error) => Err(error),
            // The role can be a new one, or the two answers of the server do not agree.
            Ok(_) => Ok(format!("The cluster said that your role does not allow you to list {}. Reload the page to check your permissions again.", api.plural)),
        }
    }

    /// The API of an object, when the cluster has it and the user may list it or read single objects.
    pub fn api(&self, api_version: &str, kind: &str) -> Option<&ApiResource> {
        let group = crate::kinds::group_of(api_version);
        let other = || self.custom.iter().map(|c| &c.api).chain(&self.single).find(|a| a.group == group && a.kind == kind);
        self.kind(group, kind).map(|k| &k.api).or_else(other)
    }

    /// What to ask for to see the kind in the `selected` namespaces. Without any it is the whole cluster, or the part of it that the role allows.
    /// `None` means that the role allows the kind in none of them.
    pub fn query(&self, kind: &Kind, selected: &[String]) -> Option<Query> {
        let namespaces = if kind.namespaced { self.access.narrow(&kind.api, selected)? } else { Vec::new() };
        Some(Query { namespaces, fallback: self.namespaces.clone(), ..Query::default() })
    }

    /// The same for a page with many kinds. Without a choice of the user it has only the namespaces that `shows` allows.
    pub fn own_query(&self, kind: &Kind, selected: &[String]) -> Option<Query> {
        let namespaces = if kind.namespaced { self.access.narrow_own(&kind.api, selected)? } else { Vec::new() };
        Some(Query { namespaces, fallback: self.namespaces.clone(), ..Query::default() })
    }

    /// The names of all namespaces that Rens knows, also those that `shows` hides.
    pub fn all_namespaces(&self) -> Vec<String> {
        self.served.guess.iter().filter(|_| self.access.is_by_namespace()).chain(&self.served.namespaces).cloned().collect()
    }

    /// Whether the list of this kind can have objects of this namespace.
    pub fn shows_in(&self, api: &ApiResource, namespace: &str) -> bool {
        self.access.shows_in(api, namespace)
    }

    /// Whether the user can see something in this namespace.
    pub fn shows(&self, namespace: &str) -> bool {
        self.access.shows(namespace)
    }

    pub fn kind(&self, group: &str, kind: &str) -> Option<&Arc<Kind>> {
        self.kinds.iter().find(|k| k.api.kind == kind && k.api.group == group)
    }

    /// The kind of the objects where Helm keeps its releases: secrets, unless the user chose the config maps with `HELM_DRIVER`.
    pub fn helm_storage(&self) -> &'static str {
        match self.connection.variable("HELM_DRIVER") {
            // Helm knows both names, only in small letters.
            Some("configmap" | "configmaps") => "ConfigMap",
            _ => "Secret",
        }
    }

    /// Reads the CRD of a custom resource for its columns. A user who may not read it gets a few usual ones.
    pub async fn custom_kind(&self, resource: &CustomResource) -> Result<Kind> {
        let crd = KINDS.iter().find(|k| k.menu == Menu::Custom).ok_or_else(|| Error::Invalid("no kind for CRDs".into()))?;
        let object = match timed(Api::<DynamicObject>::all_with(self.client.clone(), &crd.api).get(&resource.crd_name())).await {
            Err(Error::Forbidden(_)) => return Ok(Kind::custom_without_crd(resource.api.clone(), resource.namespaced)),
            object => object?,
        };
        let object = serde_json::to_value(object).map_err(|e| Error::Kube(e.to_string()))?;
        Kind::custom(&object).ok_or_else(|| Error::Kube(format!("{} is not served by the cluster", resource.crd_name())))
    }
}

/// A distribution that has its own logo, as Freelens detects it.
pub fn distribution(version: &str, server: &str) -> &'static str {
    let version = version.to_lowercase();
    let known = [
        ("gke", "gke"), ("eks", "eks"), ("iks", "iks"), ("k3s", "k3s"), ("k0s", "k0s"), ("rke2", "rke2"), ("aliyun", "alibaba"),
        ("-tke", "tencent"), ("vmware", "vmware"), ("mirantis", "mirantis"), ("docker", "docker-desktop"),
    ];
    if let Some((_, name)) = known.iter().find(|(mark, _)| version.contains(mark)) {
        return name;
    }
    let hosts = [("azmk8s.io", "aks"), ("k8s.ondigitalocean.com", "digitalocean"), ("eks.amazonaws.com", "eks"), ("127.0.0.1", "local"), ("localhost", "local")];
    hosts.iter().find(|(host, _)| server.contains(host)).map_or("kubernetes", |(_, name)| name)
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A cluster with all known kinds.
    pub fn cluster(client: Client) -> Cluster {
        Cluster {
            connection: crate::connection::tests::connection(client.clone()),
            client,
            version: String::new(),
            admin: false,
            namespaces: Vec::new(),
            namespaces_are_fixed: false,
            kinds: KINDS.to_vec(),
            custom: Vec::new(),
            watches: Watches::default(),
            access: Access::default(),
            served: Arc::default(),
            check: None,
            single: Vec::new(),
            asks_rights: true,
            rights: Arc::default(),
        }
    }

    #[test]
    fn the_releases_show_where_helm_keeps_them() {
        use futures::StreamExt;
        let client = crate::connection::tests::server(|_| futures::stream::empty().boxed());
        for (driver, kind) in [(None, "Secret"), (Some(""), "Secret"), (Some("secret"), "Secret"), (Some("configmap"), "ConfigMap"), (Some("configmaps"), "ConfigMap")] {
            let mut cluster = cluster(client.clone());
            let env = driver.map(|driver| ("HELM_DRIVER".into(), driver.into())).into_iter().collect();
            cluster.connection = crate::connection::tests::connection_with(client.clone(), env);
            assert_eq!(cluster.helm_storage(), kind, "{driver:?}");
        }
    }

    #[test]
    fn a_refresh_fails_when_a_part_does_not_answer() {
        let (late, denied) = (|| Err::<(), _>(Error::Kube("late".into())), || Err::<(), _>(Error::Forbidden("no".into())));
        assert!(optional(late(), true).is_err());
        assert!(matches!(optional(late(), false), Ok(None)));
        assert!(matches!(optional(denied(), true), Ok(None)));
    }

    #[test]
    fn distributions() {
        assert_eq!(distribution("v1.30.2-gke.100", ""), "gke");
        assert_eq!(distribution("v1.30.2", "https://x.azmk8s.io:443"), "aks");
        assert_eq!(distribution("v1.30.2", "https://10.0.0.1"), "kubernetes");
    }
}
