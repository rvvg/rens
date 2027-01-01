//! Finds the Prometheus of a cluster and reads metrics from it, in the ways Freelens knows.

mod queries;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use futures::StreamExt;
use futures::future::join_all;
use k8s_openapi::api::core::v1::{Pod, Service};
use kube::api::ListParams;
use kube::{Api, Client, Config};
use serde::Deserialize;

use crate::cluster::{Cluster, timed};
use crate::state::ClusterPreferences;
use crate::watch::Query;
use crate::{Error, Result};
pub use rens_domain::metrics::{Answer, Range, Scope, Series, Window, last};

/// A kind of installation. Each one has a service of its own and labels of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    Helm14,
    Helm,
    Lens,
    OpenShift,
    Operator,
    Stacklight,
    Victoria,
    Gke,
}

impl Provider {
    /// In the order of detection. GKE has fewer numbers, so it is the last one.
    pub const ALL: [Self; 8] = [Self::Helm14, Self::Helm, Self::Lens, Self::OpenShift, Self::Operator, Self::Stacklight, Self::Victoria, Self::Gke];

    /// The name in the settings, the same as in Freelens. Freelens does not know `VictoriaMetrics`.
    pub fn id(self) -> &'static str {
        match self {
            Self::Helm14 => "helm14",
            Self::Helm => "helm",
            Self::Lens => "lens",
            Self::OpenShift => "openshift",
            Self::Operator => "operator",
            Self::Stacklight => "stacklight",
            Self::Victoria => "victoria-metrics",
            Self::Gke => "gke",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Helm14 => "Helm 14.x",
            Self::Helm => "Helm",
            Self::Lens => "Lens",
            Self::OpenShift => "OpenShift",
            Self::Operator => "Prometheus Operator",
            Self::Stacklight => "Stacklight",
            Self::Victoria => "VictoriaMetrics",
            Self::Gke => "Google Managed Prometheus",
        }
    }

    /// The user can give the address of the service.
    pub fn has_address(self) -> bool {
        self != Self::Lens
    }

    pub fn find(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.id() == id)
    }
}

#[derive(Deserialize)]
struct Reply {
    data: ReplyData,
}

#[derive(Deserialize)]
struct ReplyData {
    result: Vec<ReplySeries>,
}

#[derive(Deserialize)]
struct ReplySeries {
    #[serde(default)]
    metric: BTreeMap<String, String>,
    #[serde(default)]
    values: Vec<(f64, String)>,
}

fn series(text: &str) -> Result<Vec<Series>> {
    let reply: Reply = serde_json::from_str(text).map_err(|e| Error::Kube(format!("Prometheus sent an answer that is not understood: {e}")))?;
    let point = |(time, value): (f64, String)| value.parse::<f64>().ok().filter(|v| v.is_finite()).map(|v| (time.round() as i64, v));
    Ok(reply.data.result.into_iter().map(|s| Series { labels: s.metric, points: s.values.into_iter().filter_map(point).collect() }).collect())
}

/// `application/x-www-form-urlencoded`
fn encode(text: &str) -> String {
    text.bytes()
        .map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { char::from(b).to_string() } else { format!("%{b:02X}") })
        .collect()
}

/// One attempt to see whether a service is a Prometheus with numbers.
const PROBE: Duration = Duration::from_secs(8);
/// All parts of a page share the result of a failed search for this time.
const FAILED: Duration = Duration::from_secs(30);
/// A Prometheus that is not the best one stays for this time. The best one can work again then.
const SECOND: Duration = Duration::from_secs(300);

struct Found {
    provider: Provider,
    client: Client,
    /// The path before `/api/v1/query_range`.
    path: String,
    /// The cluster to filter on, when the numbers of several GKE clusters are in one place.
    cluster: Option<String>,
}

/// The Prometheus of one connected cluster, with the settings of the user.
pub struct Prometheus {
    client: Client,
    settings: ClusterPreferences,
    /// Where the user may list services. `None` means nowhere.
    places: Mutex<Option<Query>>,
    /// The lock is held during a search, so all who wait get its result.
    search: tokio::sync::Mutex<Search>,
}

/// The result of the last search.
#[derive(Default)]
struct Search {
    found: Option<Arc<Found>>,
    /// When to look for a better one.
    again: Option<Instant>,
    /// When the search failed, where it looked, and why it failed.
    failed: Option<(Instant, Option<Query>, String)>,
}

impl Prometheus {
    pub fn new(client: Client, settings: ClusterPreferences) -> Self {
        Self { client, settings, places: Mutex::new(Some(Query::default())), search: tokio::sync::Mutex::default() }
    }

    /// Two settings that find the same numbers.
    pub fn is_for(&self, other: &ClusterPreferences) -> bool {
        let s = &self.settings;
        s.prometheus == other.prometheus
            && s.prometheus_provider == other.prometheus_provider
            && s.prometheus_request_method == other.prometheus_request_method
            && s.filesystem_mountpoints == other.filesystem_mountpoints
    }

    pub async fn provider(&self) -> Result<Provider> {
        Ok(self.found().await?.provider)
    }

    /// The role can allow the services only in some namespaces.
    pub fn look_in(&self, cluster: &Cluster) {
        let places = cluster.kind("", "Service").and_then(|kind| cluster.query(kind, &[]));
        *self.places.lock().unwrap_or_else(PoisonError::into_inner) = places;
    }

    async fn found(&self) -> Result<Arc<Found>> {
        let mut search = self.search.lock().await;
        if let Some(found) = search.found.as_ref().filter(|_| search.again.is_none_or(|again| Instant::now() < again)) {
            return Ok(found.clone());
        }
        let places = self.places.lock().unwrap_or_else(PoisonError::into_inner).clone();
        if let Some((_, _, text)) = search.failed.as_ref().filter(|(at, old, _)| at.elapsed() < FAILED && *old == places) {
            return Err(Error::Kube(text.clone()));
        }
        match self.search(places.clone()).await {
            Ok((found, is_best)) => {
                let found = Arc::new(found);
                *search = Search { found: Some(found.clone()), again: (!is_best).then(|| Instant::now() + SECOND), failed: None };
                Ok(found)
            }
            Err(error) => {
                *search = Search { failed: Some((Instant::now(), places, error.to_string())), ..Search::default() };
                Err(error)
            }
        }
    }

    /// The first Prometheus that has numbers, and whether it is the best one that this cluster has.
    async fn search(&self, places: Option<Query>) -> Result<(Found, bool)> {
        let wanted = self.settings.prometheus_provider.as_ref().and_then(|p| Provider::find(&p.kind));
        let own = self.settings.prometheus.clone().unwrap_or_default();
        // The settings keep the route when the user chooses another provider.
        let direct = if wanted == Some(Provider::OpenShift) { own.direct_url.trim() } else { "" };
        if let Some(provider) = wanted
            && (!own.service.is_empty() || !direct.is_empty())
        {
            // The user knows better than a probe.
            let place = Place { provider, namespace: own.namespace, service: own.service, port: own.port.into(), prefix: "", cluster: None };
            if direct.is_empty() {
                return Ok((self.behind_api(place), true));
            }
            let mut config = Config::new(direct.trim_end_matches('/').parse().map_err(|e| Error::Invalid(format!("the address {direct} is not a URL: {e}")))?);
            if !own.bearer_token.is_empty() {
                config.auth_info.token = Some(own.bearer_token.0.clone().into());
            }
            return Ok((Found { provider, client: Client::try_from(config)?, path: own.prefix.trim_end_matches('/').to_owned(), cluster: None }, true));
        }

        let services = Services::new(self.client.clone(), places);
        let providers = wanted.map_or_else(|| Provider::ALL.to_vec(), |provider| vec![provider]);
        // The order stays, and the search ends at the first good one. So a usual cluster does not get all the questions.
        let candidates = futures::stream::iter(providers).map(|provider| find(&services, provider)).buffered(3).flat_map(futures::stream::iter);
        let mut probes = std::pin::pin!(candidates.map(|place| async {
            let name = format!("{}/{}", place.namespace, place.service);
            let found = self.behind_api(place);
            let has_numbers = self.probe(&found).await;
            (name, found, has_numbers)
        }).buffered(4));
        let (mut spare, mut failure, mut is_best) = (None, None, true);
        while let Some((name, found, has_numbers)) = probes.next().await {
            match has_numbers {
                Ok(true) => return Ok((found, is_best)),
                Ok(false) => _ = spare.get_or_insert(found),
                Err(error) => _ = failure.get_or_insert_with(|| format!("Prometheus {name} does not work: {error}")),
            }
            is_best = false;
        }
        if let Some(found) = spare {
            return Ok((found, false));
        }
        Err(Error::Kube(failure.unwrap_or_else(|| services.reason(wanted.map_or("Prometheus", Provider::title)))))
    }

    /// The way to a service through the API server.
    fn behind_api(&self, place: Place) -> Found {
        let own = self.settings.prometheus.as_ref();
        let https = if own.is_some_and(|own| own.https) { "https:" } else { "" };
        let Place { provider, namespace, service, port, prefix, cluster } = place;
        let prefix = own.map(|own| own.prefix.trim_end_matches('/')).filter(|own| !own.is_empty()).unwrap_or(prefix);
        Found { provider, client: self.client.clone(), path: format!("/api/v1/namespaces/{namespace}/services/{https}{service}:{port}/proxy{prefix}"), cluster }
    }

    /// Whether this Prometheus has numbers for the queries of its provider. A slow or an empty one is not an error, because it can be the only one.
    /// The requests are like those of the charts, because the role can allow only one of the methods.
    async fn probe(&self, found: &Found) -> Result<bool> {
        let now = jiff::Timestamp::now().as_second();
        let window = Window { start: now - 60, end: now, step: 60 };
        // One is from the node exporter, and the other from the kubelet.
        let texts = ["memoryUsage", "workloadMemoryUsage"].into_iter().filter_map(|name| queries::text(found.provider, found.cluster.as_deref(), &Scope::Cluster(Vec::new()), name, "/"));
        let results = join_all(texts.map(|text| async move { tokio::time::timeout(PROBE, self.send(found, &text, window)).await })).await;
        let (mut has_numbers, mut failure) = (false, None);
        for result in results {
            match result {
                Ok(Ok(text)) => match series(&text) {
                    Ok(series) => has_numbers |= series.iter().any(|s| !s.points.is_empty()),
                    Err(error) => failure = Some(error),
                },
                // Prometheus itself refuses a query like this.
                Ok(Err(Failure::Kube(kube::Error::Api(status)))) if [400, 422].contains(&status.code) => {}
                Ok(Err(error)) => failure = Some(error.into()),
                Err(_) => {}
            }
        }
        match failure {
            Some(error) if !has_numbers => Err(error),
            _ => Ok(has_numbers),
        }
    }

    /// One failed query does not hide the others. It is an error only when all of them fail.
    pub async fn ask(&self, scope: &Scope, names: &[&'static str], window: Window) -> Result<Answer> {
        let kept = self.found().await?;
        let found = &*kept;
        let mountpoints = if self.settings.filesystem_mountpoints.is_empty() { "/|/local" } else { &self.settings.filesystem_mountpoints };
        let texts = names.iter().filter_map(|name| Some((*name, queries::text(found.provider, found.cluster.as_deref(), scope, name, mountpoints)?)));
        let results = join_all(texts.map(|(name, text)| async move { (name, self.query(found, &text, window).await) })).await;
        let (mut answer, mut failure) = (Answer::new(), None);
        for (name, result) in results {
            match result {
                Ok(series) => _ = answer.insert(name, series),
                Err(error) => failure = Some(error),
            }
        }
        match failure {
            Some(error) if answer.is_empty() => {
                // The service can be gone, or have another name or port. The next question searches again.
                let mut search = self.search.lock().await;
                search.found.take_if(|found| Arc::ptr_eq(found, &kept));
                Err(error)
            }
            _ => Ok(answer),
        }
    }

    /// One request, without a repeat.
    async fn send(&self, found: &Found, text: &str, window: Window) -> std::result::Result<String, Failure> {
        let Window { start, end, step } = window;
        let form = format!("query={}&start={start}&end={end}&step={step}", encode(text));
        let path = format!("{}/api/v1/query_range", found.path);
        let request = if self.settings.prometheus_request_method == "GET" {
            http::Request::get(format!("{path}?{form}")).body(Vec::new())
        } else {
            http::Request::post(&path).header("Content-Type", "application/x-www-form-urlencoded;charset=UTF-8").body(form.into_bytes())
        };
        let request = request.map_err(|e| Failure::Address(format!("the address of Prometheus is wrong: {e}")))?;
        found.client.request_text(request).await.map_err(Failure::Kube)
    }

    async fn query(&self, found: &Found, text: &str, window: Window) -> Result<Vec<Series>> {
        for attempt in 1.. {
            let started = Instant::now();
            let error = match tokio::time::timeout(Duration::from_secs(150), self.send(found, text, window)).await {
                Ok(Ok(text)) => return series(&text),
                Ok(Err(error)) => error,
                Err(_) => return Err(Error::Kube("Prometheus did not answer in 150 s".into())),
            };
            if attempt == 5 || !matches!(&error, Failure::Kube(error) if is_transient(error, started.elapsed())) {
                return Err(error.into());
            }
            tokio::time::sleep(Duration::from_secs(attempt)).await;
        }
        Ok(Vec::new())
    }
}

enum Failure {
    /// The settings make no valid address.
    Address(String),
    Kube(kube::Error),
}

impl From<Failure> for Error {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::Address(text) => Self::Invalid(text),
            Failure::Kube(error) => error.into(),
        }
    }
}

/// A repeat can help when nothing answered, or when a proxy on the way was not ready.
fn is_transient(error: &kube::Error, took: Duration) -> bool {
    if took >= Duration::from_secs(10) {
        return false;
    }
    match error {
        kube::Error::Api(status) => {
            let text = status.message.to_lowercase();
            let timed_out = ["timeout", "timed out", "time out", "deadline exceeded"].iter().any(|t| text.contains(t));
            status.code >= 500 && status.code != 504 && !timed_out
        }
        kube::Error::HyperError(_) | kube::Error::Service(_) => true,
        _ => false,
    }
}

struct Place {
    provider: Provider,
    namespace: String,
    service: String,
    port: i32,
    /// The start of the path that this kind of service needs. The one from the settings wins.
    prefix: &'static str,
    cluster: Option<String>,
}

/// The services that the user may see.
struct Services {
    client: Client,
    places: Option<Query>,
    /// The services of the allowed namespaces, when the role does not allow a list of the whole cluster.
    own: tokio::sync::OnceCell<Vec<Service>>,
    /// The first error that is not about the role.
    failure: Mutex<Option<String>>,
}

impl Services {
    fn new(client: Client, places: Option<Query>) -> Self {
        Self { client, places, own: tokio::sync::OnceCell::new(), failure: Mutex::default() }
    }

    fn note(&self, error: &Error) {
        if !matches!(error, Error::Forbidden(_) | Error::Gone(_)) {
            self.failure.lock().unwrap_or_else(PoisonError::into_inner).get_or_insert_with(|| error.to_string());
        }
    }

    async fn named(&self, name: &str, namespace: &str) -> Option<Service> {
        timed(Api::<Service>::namespaced(self.client.clone(), namespace).get(name)).await.inspect_err(|error| self.note(error)).ok()
    }

    /// `labels` has parts like `name=value`, or only the name.
    async fn labelled(&self, labels: &str) -> Vec<Service> {
        let Some(places) = &self.places else { return Vec::new() };
        let namespaces = if places.namespaces.is_empty() {
            match timed(Api::<Service>::all(self.client.clone()).list(&ListParams::default().labels(labels))).await {
                Ok(list) => return list.items,
                Err(Error::Forbidden(_)) => &places.fallback,
                Err(error) => {
                    self.note(&error);
                    return Vec::new();
                }
            }
        } else {
            &places.namespaces
        };
        let has = |service: &Service, label: &str| {
            let (name, value) = label.split_once('=').map_or((label, None), |(name, value)| (name, Some(value)));
            service.metadata.labels.as_ref().and_then(|own| own.get(name)).is_some_and(|own| value.is_none_or(|value| own == value))
        };
        // One list for each namespace is enough for all the labels.
        let own = self.own.get_or_init(|| self.of(namespaces)).await;
        own.iter().filter(|service| labels.split(',').all(|label| has(service, label))).cloned().collect()
    }

    async fn of(&self, namespaces: &[String]) -> Vec<Service> {
        let one = |namespace: &String| {
            let api = Api::<Service>::namespaced(self.client.clone(), namespace);
            async move { timed(api.list(&ListParams::default())).await.inspect_err(|error| self.note(error)).map(|list| list.items).unwrap_or_default() }
        };
        futures::stream::iter(namespaces.iter().map(one).collect::<Vec<_>>()).buffered(16).concat().await
    }

    /// Why there is no service of `what`.
    fn reason(&self, what: &str) -> String {
        const HELP: &str = "You can choose a provider and give the address of its service in the settings.";
        if let Some(error) = &*self.failure.lock().unwrap_or_else(PoisonError::into_inner) {
            return format!("Rens could not look for {what}: {error}");
        }
        let namespaces = self.places.as_ref().map(|places| if places.namespaces.is_empty() { &places.fallback } else { &places.namespaces });
        match (self.own.get(), namespaces) {
            (_, None) => format!("Your role does not allow you to list services, so Rens cannot find {what}. {HELP}"),
            (Some(_), Some(names)) if names.is_empty() => format!("Your role does not allow you to list services, so Rens cannot find {what}. {HELP}"),
            (Some(_), _) => format!("No {what} is in the namespaces where you may list services. {HELP}"),
            (None, _) => format!("No {what} is in this cluster."),
        }
    }
}

/// The services of an installation, the first ones as Freelens orders them.
async fn find(services: &Services, provider: Provider) -> Vec<Place> {
    let place = |service: Service, port: Option<i32>, cluster| {
        let port = port.or_else(|| Some(service.spec.as_ref()?.ports.as_ref()?.first()?.port))?;
        Some(Place { provider, namespace: service.metadata.namespace?, service: service.metadata.name?, port, prefix: "", cluster })
    };
    let all = |found: Vec<Service>| found.into_iter().filter_map(|service| place(service, None, None)).collect();
    match provider {
        Provider::Helm14 => all(services.labelled("app=prometheus,component=server,heritage=Helm").await),
        Provider::Helm => all(services.labelled("app.kubernetes.io/name=prometheus,app.kubernetes.io/component=server,app.kubernetes.io/managed-by=Helm").await),
        Provider::Lens => all(services.named("prometheus", "lens-metrics").await.into_iter().collect()),
        Provider::OpenShift => all(services.named("prometheus-k8s", "openshift-monitoring").await.into_iter().collect()),
        Provider::Operator => all(services.labelled("operated-prometheus=true").await),
        // Both are names of labels that a service must have.
        Provider::Stacklight => {
            let mut found = services.labelled("prometheus-server").await;
            found.extend(services.labelled("stacklight").await);
            all(found)
        }
        // The operator and the Helm charts have different labels.
        Provider::Victoria => {
            let named = |name: &'static str| async move { services.labelled(&format!("app.kubernetes.io/name={name}")).await };
            let (single, chart, mut select, parts) = tokio::join!(named("vmsingle"), named("victoria-metrics-single"), named("vmselect"), named("victoria-metrics-cluster"));
            // The chart of the cluster gives one name to all its parts. Its older versions have the part in `app`.
            let is_select = |service: &Service| ["app.kubernetes.io/component", "app"].iter().any(|label| service.metadata.labels.as_ref().and_then(|own| own.get(*label)).is_some_and(|part| part == "vmselect"));
            select.extend(parts.into_iter().filter(is_select));
            let mut found: Vec<Place> = all(single.into_iter().chain(chart).collect());
            // shortcut: only the numbers of the tenant 0, the others need the path in the settings.
            found.extend(all(select).into_iter().map(|place| Place { prefix: "/select/0/prometheus", ..place }));
            found
        }
        Provider::Gke => {
            let mut candidates = Vec::new();
            for name in ["gmp-frontend", "frontend"] {
                candidates.extend(join_all(["gmp-public", "gmp-system", "monitoring", "default"].map(|namespace| services.named(name, namespace))).await.into_iter().flatten());
            }
            candidates.extend(services.labelled("app=gmp-frontend").await);
            candidates.extend(services.labelled("app=frontend").await);
            for service in candidates {
                if runs_gke_frontend(&services.client, &service).await {
                    let port = service.spec.as_ref().and_then(|s| s.ports.as_ref()?.iter().find(|p| p.name.as_deref() == Some("web"))).map(|p| p.port);
                    let cluster = service.metadata.annotations.as_ref().and_then(|a| a.get("freelens.app/gke-cluster-name"));
                    let cluster = cluster.map(|c| c.trim().to_owned()).filter(|c| !c.is_empty());
                    return place(service, port, cluster).into_iter().collect();
                }
            }
            Vec::new()
        }
    }
}

/// `frontend` is a common name, so the image of a pod decides.
async fn runs_gke_frontend(client: &Client, service: &Service) -> bool {
    const IMAGE: &str = "gke.gcr.io/prometheus-engine/frontend";
    let selector = service.spec.as_ref().and_then(|s| s.selector.as_ref()).filter(|s| !s.is_empty());
    let (Some(namespace), Some(selector)) = (&service.metadata.namespace, selector) else { return false };
    let labels = selector.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(",");
    let pods = timed(Api::<Pod>::namespaced(client.clone(), namespace).list(&ListParams::default().labels(&labels))).await;
    let is_frontend = |image: &str| image.strip_prefix(IMAGE).is_some_and(|rest| rest.is_empty() || rest.starts_with([':', '@']));
    let runs = |pod: Pod| pod.spec.is_some_and(|s| s.containers.iter().any(|c| c.image.as_deref().is_some_and(is_frontend)));
    pods.is_ok_and(|pods| pods.items.into_iter().any(runs))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use serde_json::{Value, json};

    use super::*;
    use crate::cluster::RUNTIME;
    use crate::state::{PrometheusProvider, PrometheusService};

    #[test]
    fn the_last_step_is_the_end_of_the_range() {
        let day = 86400;
        for (length, step) in [(300, 60), (4 * 3600, 60), (day, 600), (4 * day, 3600), (14 * day, 10800), (30 * day, 21600), (30 * day + 1, 43200)] {
            assert_eq!(Range::Last(length).window(100 * day).step, step, "{length}");
        }
        let window = Range::Between(1_000_000, 1_000_000 + 241 * 3600).window(0);
        assert_eq!(window, Window { start: 1_000_000 - 7200, end: 1_000_000 + 241 * 3600, step: 10800 });
        assert_eq!(Range::Between(500, 100).window(0), Window { start: 40, end: 100, step: 60 });
        Range::Between(i64::MAX, i64::MIN).window(i64::MAX);
        Range::Last(i64::MIN).window(i64::MIN);
    }

    #[test]
    fn answers() {
        let text = r#"{"status": "success", "data": {"resultType": "matrix", "result": [
            {"metric": {"node": "a"}, "values": [[100.4, "1.5"], [160, "NaN"], [220, "+Inf"], [280, "2"]]}, {"metric": {}}]}}"#;
        let parsed = series(text).unwrap();
        assert_eq!(parsed[0].points, [(100, 1.5), (280, 2.)]);
        assert_eq!((parsed[0].labels["node"].as_str(), parsed[1].points.len()), ("a", 0));
        for bad in ["", "{}", "<html>", r#"{"data": {"result": [{"values": [["1", 1]]}]}}"#] {
            assert!(series(bad).is_err(), "{bad}");
        }
        assert_eq!(encode(r#"sum(a{b="ё"}[5m])"#), "sum%28a%7Bb%3D%22%D1%91%22%7D%5B5m%5D%29");
    }

    #[test]
    fn repeats_only_what_can_get_better() {
        let api = |code, text: &str| kube::Error::Api(kube::core::Status::failure(text, "").with_code(code).boxed());
        let short = Duration::from_secs(1);
        assert!(is_transient(&api(502, "bad gateway"), short) && is_transient(&api(503, ""), short));
        for (code, text) in [(504, ""), (503, "query timed out"), (422, ""), (403, "forbidden"), (404, "")] {
            assert!(!is_transient(&api(code, text), short), "{code} {text}");
        }
        assert!(!is_transient(&api(502, ""), Duration::from_secs(11)));
    }

    const FULL: &str = r#"{"status": "success", "data": {"result": [{"metric": {}, "values": [[1, "1"]]}]}}"#;
    const EMPTY: &str = r#"{"status": "success", "data": {"result": []}}"#;

    fn service(namespace: &str, name: &str) -> Value {
        json!({"metadata": {"name": name, "namespace": namespace, "labels": {"operated-prometheus": "true"}}, "spec": {"ports": [{"port": 9090}]}})
    }

    /// A Prometheus Operator with these services. `answer` gets `namespace/name` of a query, or the path of another request, and gives a status and a text. It can say `None` for the usual answer.
    fn source(services: &[(&'static str, &'static str)], answer: impl Fn(&str) -> Option<(u16, String)> + Send + Sync + 'static) -> (Arc<Prometheus>, Arc<Mutex<Vec<String>>>) {
        let services = services.to_vec();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let log = asked.clone();
        let client = crate::connection::tests::server_with_status(move |url| {
            let path = url.split('?').next().unwrap();
            let parts: Vec<_> = path.split('/').collect();
            // /api/v1/namespaces/{namespace}/services/{name}:{port}/proxy/...
            let is_query = path.contains("/proxy/");
            let what = if is_query { format!("{}/{}", parts[4], parts[6].split(':').next().unwrap()) } else { path.to_owned() };
            log.lock().unwrap().push(what.clone());
            let (status, text) = answer(&what).unwrap_or_else(|| {
                let of = |namespace: Option<&str>| {
                    let items: Vec<_> = services.iter().filter(|(own, _)| namespace.is_none_or(|n| n == *own)).map(|(n, name)| service(n, name)).collect();
                    (200, json!({"apiVersion": "v1", "kind": "ServiceList", "metadata": {}, "items": items}).to_string())
                };
                match parts[..] {
                    _ if is_query => (200, FULL.to_owned()),
                    ["", "api", "v1", "services"] if url.contains("operated-prometheus") => of(None),
                    ["", "api", "v1", "namespaces", namespace, "services"] => of(Some(namespace)),
                    ["", "api", "v1", "services"] => (200, json!({"metadata": {}, "items": []}).to_string()),
                    _ => (404, failure(404)),
                }
            });
            (status, futures::stream::iter([Ok(text)]).boxed())
        });
        (Arc::new(Prometheus::new(client, ClusterPreferences::default())), asked)
    }

    fn failure(code: u16) -> String {
        json!({"kind": "Status", "apiVersion": "v1", "metadata": {}, "status": "Failure", "message": format!("failure {code}"), "code": code}).to_string()
    }

    fn chosen(source: &Prometheus) -> std::result::Result<String, String> {
        let found = RUNTIME.block_on(source.found()).map_err(|error| error.to_string())?;
        let parts: Vec<_> = found.path.split('/').collect();
        Ok(format!("{}/{}", parts[4], parts[6]))
    }

    #[test]
    fn a_service_that_does_not_work_gives_way_to_the_next_one() {
        // No endpoints, no right for the proxy, a page for the login, and no numbers.
        for (status, text) in [(503, failure(503)), (403, failure(403)), (200, "<html>".to_owned()), (200, EMPTY.to_owned()), (400, failure(400))] {
            let started = Instant::now();
            let answer = text.clone();
            let (source, _) = source(&[("a", "one"), ("b", "two")], move |what| (what == "a/one").then(|| (status, answer.clone())));
            assert_eq!(chosen(&source).as_deref(), Ok("b/two:9090"), "{status} {text}");
            // There is no wait for a repeat, and the better one gets another chance later.
            assert!(started.elapsed() < Duration::from_secs(1));
            assert!(RUNTIME.block_on(source.search.lock()).again.is_some());
        }
        let (source, _) = source(&[("a", "one"), ("b", "two")], |_| None);
        assert_eq!(chosen(&source).as_deref(), Ok("a/one:9090"));
        assert!(RUNTIME.block_on(source.search.lock()).again.is_none());
    }

    #[test]
    fn an_empty_prometheus_is_better_than_none() {
        let (source, _) = source(&[("a", "one"), ("b", "two")], |what| match what {
            "a/one" => Some((503, failure(503))),
            "b/two" => Some((200, EMPTY.to_owned())),
            _ => None,
        });
        assert_eq!(chosen(&source).as_deref(), Ok("b/two:9090"));
    }

    #[test]
    fn a_failed_search_has_a_reason_and_happens_once() {
        let (source, asked) = source(&[("a", "one")], |what| (what == "a/one").then(|| (403, failure(403))));
        let ask = || source.found();
        for result in RUNTIME.block_on(join_all([ask(), ask()])) {
            assert_eq!(result.err().unwrap().to_string(), "Prometheus a/one does not work: failure 403");
        }
        // The two queries of one probe.
        assert_eq!(asked.lock().unwrap().iter().filter(|what| *what == "a/one").count(), 2);
    }

    #[test]
    fn the_search_goes_on_in_the_namespaces_of_the_user() {
        let whole = |what: &str| (what == "/api/v1/services").then(|| (403, failure(403)));
        let (source, asked) = source(&[("a", "one"), ("b", "two")], whole);
        let set = |places: Option<Query>| *source.places.lock().unwrap() = places;
        let names = |names: &[&str]| names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>();
        assert!(chosen(&source).unwrap_err().starts_with("Your role does not allow you to list services"));
        set(None);
        assert!(chosen(&source).unwrap_err().starts_with("Your role does not allow you to list services"));
        // Another place starts a new search at once.
        set(Some(Query { namespaces: names(&["c"]), ..Query::default() }));
        assert!(chosen(&source).unwrap_err().starts_with("No Prometheus is in the namespaces where you may list services"));
        set(Some(Query { fallback: names(&["b", "c"]), ..Query::default() }));
        assert_eq!(chosen(&source).as_deref(), Ok("b/two:9090"));
        // All labels share one list of a namespace.
        assert_eq!(asked.lock().unwrap().iter().filter(|what| *what == "/api/v1/namespaces/b/services").count(), 1);
    }

    #[test]
    fn a_service_that_is_gone_starts_a_new_search() {
        let is_gone = Arc::new(AtomicBool::new(false));
        let gone = is_gone.clone();
        let (source, _) = source(&[("a", "one"), ("b", "two")], move |what| (what == "a/one" && gone.load(Ordering::Relaxed)).then(|| (404, failure(404))));
        let window = Range::default().window(1_000_000);
        let ask = || RUNTIME.block_on(source.ask(&Scope::Nodes, &["cpuUsage"], window));
        assert!(ask().is_ok());
        assert_eq!(chosen(&source).as_deref(), Ok("a/one:9090"));
        is_gone.store(true, Ordering::Relaxed);
        assert!(ask().is_err());
        assert!(ask().is_ok());
        assert_eq!(chosen(&source).as_deref(), Ok("b/two:9090"));
    }

    #[test]
    fn victoria_metrics_of_the_operator_and_of_the_charts() {
        let name = "app.kubernetes.io/name";
        let part = "app.kubernetes.io/component";
        let cases = [
            (json!({name: "vmsingle", "managed-by": "vm-operator"}), 8428, Some("")),
            (json!({name: "victoria-metrics-single", part: "server"}), 8428, Some("")),
            (json!({name: "vmselect", "managed-by": "vm-operator"}), 8481, Some("/select/0/prometheus")),
            (json!({name: "victoria-metrics-cluster", part: "vmselect"}), 8481, Some("/select/0/prometheus")),
            (json!({name: "victoria-metrics-cluster", "app": "vmselect"}), 8481, Some("/select/0/prometheus")),
            // These take numbers and give none, and the last one has only logs.
            (json!({name: "victoria-metrics-cluster", part: "vminsert"}), 8480, None),
            (json!({name: "victoria-metrics-operator"}), 8080, None),
            (json!({name: "vm-logs", part: "server"}), 9428, None),
        ];
        for (labels, port, prefix) in cases {
            for own in ["", "/select/7/prometheus/"] {
                let service = json!({"metadata": {"name": "vm", "namespace": "m", "labels": labels}, "spec": {"ports": [{"port": port}]}});
                let list = json!({"apiVersion": "v1", "kind": "ServiceList", "metadata": {}, "items": [service]}).to_string();
                // With a list of one namespace Rens looks at the labels itself.
                let (source, _) = source(&[], move |what| (what == "/api/v1/namespaces/m/services").then(|| (200, list.clone())));
                let settings = ClusterPreferences { prometheus: Some(PrometheusService { prefix: own.into(), ..Default::default() }), ..ClusterPreferences::default() };
                let source = Prometheus::new(source.client.clone(), settings);
                *source.places.lock().unwrap() = Some(Query { namespaces: vec!["m".into()], ..Query::default() });
                let found = RUNTIME.block_on(source.found()).ok().map(|found| (found.provider, found.path.clone()));
                let prefix = prefix.map(|prefix| if own.is_empty() { prefix } else { own.trim_end_matches('/') });
                assert_eq!(found, prefix.map(|prefix| (Provider::Victoria, format!("/api/v1/namespaces/m/services/vm:{port}/proxy{prefix}"))), "{labels} {own}");
            }
        }
    }

    #[test]
    fn the_address_of_the_user_needs_no_probe() {
        let (source, asked) = source(&[], |_| Some((503, failure(503))));
        let settings = ClusterPreferences {
            prometheus_provider: Some(PrometheusProvider { kind: "operator".into() }),
            prometheus: Some(PrometheusService { namespace: "x".into(), service: "own".into(), port: 80, ..Default::default() }),
            ..ClusterPreferences::default()
        };
        let source = Prometheus::new(source.client.clone(), settings);
        assert_eq!(chosen(&source).as_deref(), Ok("x/own:80"));
        assert!(asked.lock().unwrap().is_empty());
    }
}
