//! Follows lists and single objects of a cluster. A list keeps rows and drops the objects.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use futures::channel::mpsc;
use futures::stream::BoxStream;
use futures::{FutureExt, SinkExt, Stream, StreamExt, TryStreamExt};
use kube::api::{ApiResource, ObjectMeta};
use kube::runtime::watcher::{self, Event};
use kube::runtime::{WatchStreamExt, watcher as start};
use kube::{Api, Client, Resource};
use tokio::time::Instant;
use serde::de::{DeserializeSeed, IgnoredAny, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use tracing::{Instrument, debug, info, warn};

use crate::cluster::RUNTIME;
use crate::json::Json;
use crate::kinds::Kind;
pub use rens_domain::items::{Errors, Item, Items, Kept, Update};

/// An object as it came, with the few fields that the watcher reads.
/// Without `WHOLE` it has no `managedFields`. They are about half of a list, and no row shows them.
#[derive(Clone, Debug)]
pub struct Object<const WHOLE: bool = true> {
    meta: ObjectMeta,
    pub value: Value,
}

/// Reads a map and skips `managedFields` in its metadata, so that they never take memory.
#[derive(Clone, Copy, PartialEq)]
enum Slim {
    Object,
    Metadata,
}

impl<'de> DeserializeSeed<'de> for Slim {
    type Value = Value;
    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Slim {
    type Value = Value;

    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("an object")
    }

    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut fields = serde_json::Map::new();
        while let Some(key) = map.next_key::<String>()? {
            let value = match (self, &*key) {
                (Self::Metadata, "managedFields") => {
                    map.next_value::<IgnoredAny>()?;
                    continue;
                }
                (Self::Object, "metadata") => map.next_value_seed(Self::Metadata)?,
                _ => map.next_value()?,
            };
            fields.insert(key, value);
        }
        Ok(Value::Object(fields))
    }
}

impl<'de, const WHOLE: bool> Deserialize<'de> for Object<WHOLE> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut value = if WHOLE { Value::deserialize(deserializer)? } else { Slim::Object.deserialize(deserializer)? };
        let text = |path| value.at(path).as_str().map(ToOwned::to_owned);
        let meta = ObjectMeta {
            name: text("/metadata/name"),
            namespace: text("/metadata/namespace"),
            uid: text("/metadata/uid"),
            resource_version: text("/metadata/resourceVersion"),
            ..Default::default()
        };
        if value.is_null() {
            value = Value::Object(serde_json::Map::new());
        }
        Ok(Self { meta, value })
    }
}

impl<const WHOLE: bool> Serialize for Object<WHOLE> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.value.serialize(serializer)
    }
}

impl<const WHOLE: bool> Resource for Object<WHOLE> {
    type DynamicType = ApiResource;
    type Scope = kube::core::DynamicResourceScope;

    fn kind(api: &ApiResource) -> Cow<'_, str> {
        api.kind.as_str().into()
    }

    fn group(api: &ApiResource) -> Cow<'_, str> {
        api.group.as_str().into()
    }

    fn version(api: &ApiResource) -> Cow<'_, str> {
        api.version.as_str().into()
    }

    fn api_version(api: &ApiResource) -> Cow<'_, str> {
        api.api_version.as_str().into()
    }

    fn plural(api: &ApiResource) -> Cow<'_, str> {
        api.plural.as_str().into()
    }

    fn meta(&self) -> &ObjectMeta {
        &self.meta
    }

    fn meta_mut(&mut self) -> &mut ObjectMeta {
        &mut self.meta
    }
}

pub fn api(client: &Client, resource: &ApiResource, namespace: Option<&str>) -> Api<Object> {
    api_of(client, resource, namespace)
}

fn api_of<const WHOLE: bool>(client: &Client, resource: &ApiResource, namespace: Option<&str>) -> Api<Object<WHOLE>> {
    match namespace {
        Some(namespace) => Api::namespaced_with(client.clone(), namespace, resource),
        None => Api::all_with(client.clone(), resource),
    }
}

/// The field selector for one object.
pub(crate) fn with_name(name: &str) -> String {
    format!("metadata.name={}", name.replace('\\', "\\\\").replace(',', "\\,").replace('=', "\\="))
}

/// What to list. An empty selector selects all.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Query {
    /// Empty means the whole cluster.
    pub namespaces: Vec<String>,
    /// Used when the whole cluster is asked for and the API server refuses.
    pub fallback: Vec<String>,
    pub labels: String,
    pub fields: String,
    /// How many objects one answer has. Zero means the usual number.
    pub page: u32,
}

/// Stops its watcher when it is dropped.
pub struct Subscription<T> {
    pub updates: mpsc::Receiver<T>,
    task: tokio::task::AbortHandle,
}

impl<T> Subscription<T> {
    pub(crate) fn new(updates: mpsc::Receiver<T>, task: tokio::task::AbortHandle) -> Self {
        Self { updates, task }
    }
}

impl<T> Drop for Subscription<T> {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub(crate) fn subscribe<T: Send + 'static, F: Future<Output = ()> + Send + 'static>(run: impl FnOnce(mpsc::Sender<T>) -> F) -> Subscription<T> {
    let (sender, updates) = mpsc::channel(16);
    Subscription::new(updates, RUNTIME.spawn(run(sender).in_current_span()).abort_handle())
}

/// Several changes in this time make one update of the screen.
const BATCH: Duration = Duration::from_millis(33);

/// One namespace, or the whole cluster.
type Scope = Option<Arc<str>>;
type Events = BoxStream<'static, (Scope, Result<Event<Object<false>>, watcher::Error>)>;

fn events(client: &Client, kind: &Kind, query: &Query, namespace: Option<&str>) -> Events {
    let config = watcher::Config {
        label_selector: Some(query.labels.clone()).filter(|s| !s.is_empty()),
        field_selector: Some(query.fields.clone()).filter(|s| !s.is_empty()),
        // A CRD can have a schema of a megabyte.
        page_size: Some(match query.page {
            0 if kind.api.kind == "CustomResourceDefinition" => 25,
            0 => 500,
            page => page,
        }),
        ..Default::default()
    };
    let scope: Option<Arc<str>> = namespace.map(Into::into);
    following(api_of(client, &kind.api, namespace), config, POLL).map(move |e| (scope.clone(), e)).boxed()
}

/// A watcher that lists again when the server does not know its version any more.
/// The one of `kube` does so only after an event in the stream. After the HTTP status 410 it asks for the same version without an end.
fn relisting<const WHOLE: bool>(api: Api<Object<WHOLE>>, config: watcher::Config) -> impl Stream<Item = Result<Event<Object<WHOLE>>, watcher::Error>> + Send {
    let new = move || start(api.clone(), config.clone()).boxed();
    futures::stream::unfold((new(), new), |(mut stream, new)| async move {
        let next = stream.next().await?;
        if next.as_ref().is_err_and(|error| code(error) == Some(410)) {
            debug!("the version is too old, so the list starts again");
            stream = new();
        }
        Some((next, (stream, new)))
    })
}

/// How often a list is read again for a user who may not watch it. A list that takes long gets a longer pause, or the server would do nothing else.
pub const POLL: Duration = Duration::from_millis(if cfg!(test) { 100 } else { 10_000 });

/// The same for the open object, which is a small request.
const POLL_OBJECT: Duration = Duration::from_millis(if cfg!(test) { 100 } else { 5_000 });

struct Follower<S> {
    stream: S,
    began: Instant,
    /// The user may not watch.
    polls: bool,
    /// The wait before the next list.
    pause: Option<Duration>,
}

/// A watcher for all users. One who may only list gets the error of the watch once, and then the whole list again and again.
fn following<const WHOLE: bool>(api: Api<Object<WHOLE>>, config: watcher::Config, every: Duration) -> impl Stream<Item = Result<Event<Object<WHOLE>>, watcher::Error>> + Send {
    let new = move || relisting(api.clone(), config.clone()).default_backoff().boxed();
    let first = Follower { stream: new(), began: Instant::now(), polls: false, pause: None };
    futures::stream::unfold((first, new), move |(mut this, new)| async move {
        if let Some(pause) = this.pause.take() {
            tokio::time::sleep(pause).await;
            (this.stream, this.began) = (new(), Instant::now());
        }
        let next = this.stream.next().await?;
        match &next {
            Err(error) if is_unwatchable(error) => (this.polls, this.pause) = (true, Some(every)),
            // The watcher would ask for the watch now.
            Ok(Event::InitDone) if this.polls => this.pause = Some((this.began.elapsed() * 10).clamp(every, Duration::from_secs(300))),
            _ => {}
        }
        Some((next, (this, new)))
    })
}

/// The updates of a list that keeps what `project` makes of each object.
/// With `by_page` the rows of each page come at once as a change. The reset with all rows comes after the last page.
pub(crate) fn start_list<T: Item>(client: Client, kind: Arc<Kind>, query: Query, by_page: bool, project: impl Fn(&Value) -> T + Send + 'static) -> Subscription<Update<T>> {
    subscribe(move |mut out| async move {
        let mut whole = !kind.namespaced || query.namespaces.is_empty();
        let per_namespace = |names: &[String]| {
            futures::stream::select_all(names.iter().map(|n| events(&client, &kind, &query, Some(n))))
        };
        let mut stream = if whole {
            futures::stream::select_all([events(&client, &kind, &query, None)])
        } else {
            per_namespace(&query.namespaces)
        };
        let mut first = true;
        // The namespaces that have not sent their first rows. A watcher can send them again later, so a number is not enough.
        let all = |names: &[String]| names.iter().map(|n| Some(n.as_str().into())).collect();
        let mut missing: Vec<Scope> = if whole { vec![None] } else { all(&query.namespaces) };
        // Rows of a namespace whose list is not complete yet.
        let mut lists: Vec<(Scope, Vec<Arc<T>>)> = Vec::new();
        // The changes that are not sent yet, by uid. `None` is a deleted object.
        let mut changed = HashMap::<Arc<str>, Option<Arc<T>>>::new();
        let mut complete = false;
        // When the first of these changes must be on the screen.
        let mut end = Instant::now();
        // Rows of a list that is not complete, which are not sent yet.
        let mut page = Vec::<Arc<T>>::new();
        loop {
            let next = if !page.is_empty() {
                // The objects of one page come without a wait between them.
                match stream.next().now_or_never() {
                    Some(next) => next,
                    None => {
                        if out.send(Update::Change(std::mem::take(&mut page), Vec::new())).await.is_err() {
                            return;
                        }
                        continue;
                    }
                }
            } else if changed.is_empty() {
                stream.next().await
            } else {
                // `timeout_at` alone does not end when each event is ready at once.
                let is_full = changed.len() >= 1000 || Instant::now() >= end;
                match if is_full { None } else { tokio::time::timeout_at(end, stream.next()).await.ok() } {
                    Some(next) => next,
                    None => {
                        let (mut rows, mut deleted) = (Vec::new(), Vec::new());
                        for (uid, row) in changed.drain() {
                            match row {
                                Some(row) => rows.push(row),
                                None => deleted.push(uid),
                            }
                        }
                        if out.send(Update::Change(rows, deleted)).await.is_err() {
                            return;
                        }
                        continue;
                    }
                }
            };
            if changed.is_empty() {
                end = Instant::now() + BATCH;
            }
            let Some((scope, event)) = next else { return };
            let update = match event {
                Ok(Event::Init) => {
                    lists.retain(|(s, _)| *s != scope);
                    lists.push((scope, Vec::new()));
                    continue;
                }
                Ok(Event::InitApply(object)) => {
                    if let Some((_, rows)) = lists.iter_mut().find(|(s, _)| *s == scope) {
                        let row = Arc::new(project(&object.value));
                        if by_page {
                            page.push(row.clone());
                        }
                        rows.push(row);
                    }
                    continue;
                }
                Ok(Event::InitDone) => {
                    // The reset has them.
                    let is_other = |row: &Arc<T>| scope.is_some() && row.namespace() != scope.as_ref();
                    page.retain(is_other);
                    changed.retain(|_, row| row.as_ref().is_none_or(is_other));
                    missing.retain(|s| *s != scope);
                    let rows = lists.iter().position(|(s, _)| *s == scope).map(|i| lists.swap_remove(i).1).unwrap_or_default();
                    Update::Reset(scope, rows)
                }
                Ok(Event::Apply(object)) => {
                    let row = Arc::new(project(&object.value));
                    changed.insert(row.uid().clone(), Some(row));
                    continue;
                }
                Ok(Event::Delete(object)) => {
                    changed.insert(object.value.str("/metadata/uid").into(), None);
                    continue;
                }
                // The rows are already here.
                Err(error) if is_unwatchable(&error) => {
                    info!(scope = scope.as_deref(), "no right to watch, so the list is read again and again");
                    if out.send(Update::Polled).await.is_err() {
                        return;
                    }
                    continue;
                }
                Err(error) if whole && kind.namespaced && !query.fallback.is_empty() && code(&error) == Some(403) => {
                    info!("no right to list the whole cluster, so each namespace gets a watcher");
                    stream = per_namespace(&query.fallback);
                    missing = all(&query.fallback);
                    (whole, complete) = (false, false);
                    lists.clear();
                    page.clear();
                    changed.clear();
                    // The new lists replace only the rows of their own namespaces.
                    if !std::mem::replace(&mut first, false) && out.send(Update::Reset(None, Vec::new())).await.is_err() {
                        return;
                    }
                    continue;
                }
                // The app says itself that the connection is lost. The rows stay, and the watcher goes on later.
                Err(error) if !first && lost(&error) => continue,
                Err(error) => {
                    let is_forbidden = code(&error) == Some(403);
                    let text = describe(error);
                    warn!(scope = scope.as_deref(), error = text, "cannot read the list");
                    Update::Failed(scope, text, is_forbidden)
                }
            };
            first = false;
            // The rows of the last missing namespace are in this update.
            let is_complete = missing.is_empty() && !std::mem::replace(&mut complete, missing.is_empty());
            if out.send(update).await.is_err() || is_complete && out.send(Update::Complete).await.is_err() {
                return;
            }
        }
    })
}

/// The connection gave this error, not the API server.
fn lost(error: &watcher::Error) -> bool {
    use kube::Error::{HyperError, ReadEvents, Service};
    use watcher::Error::{InitialListFailed, WatchFailed, WatchStartFailed};
    matches!(error, InitialListFailed(e) | WatchStartFailed(e) | WatchFailed(e) if matches!(e, HyperError(_) | ReadEvents(_) | Service(_)))
}

/// What the API server says about a request or in an event of a stream.
fn code(error: &watcher::Error) -> Option<u16> {
    use watcher::Error::{InitialListFailed, WatchError, WatchFailed, WatchStartFailed};
    match error {
        InitialListFailed(kube::Error::Api(status)) | WatchStartFailed(kube::Error::Api(status)) | WatchFailed(kube::Error::Api(status)) | WatchError(status) => Some(status.code),
        _ => None,
    }
}

/// The user may list, but not watch. The API of some servers has no watch at all.
fn is_unwatchable(error: &watcher::Error) -> bool {
    !matches!(error, watcher::Error::InitialListFailed(_)) && matches!(code(error), Some(403 | 405))
}

fn describe(error: watcher::Error) -> String {
    use watcher::Error::{InitialListFailed, WatchFailed, WatchStartFailed};
    match error {
        InitialListFailed(e) | WatchStartFailed(e) | WatchFailed(e) => crate::Error::from(e).to_string(),
        other => other.to_string(),
    }
}

/// Reads one object again and again, for a user who may not list its kind. The events are those of a list.
fn getting(api: Api<Object>, name: String) -> impl Stream<Item = Result<Event<Object>, watcher::Error>> + Send {
    let read = move |number: u64| {
        let (api, name) = (api.clone(), name.clone());
        async move {
            if number > 0 {
                tokio::time::sleep(POLL_OBJECT).await;
            }
            let object = api.get_opt(&name).await.map_err(watcher::Error::InitialListFailed)?;
            let events = [Some(Event::Init), object.map(Event::InitApply), Some(Event::InitDone)];
            Ok(futures::stream::iter(events.into_iter().flatten().map(Ok)))
        }
    };
    futures::stream::iter(0..).then(read).try_flatten()
}

/// The open object. `None` means that it is deleted. Of several changes in a short time only the last one comes.
pub fn object(client: Client, resource: ApiResource, namespace: Option<String>, name: String) -> Subscription<Result<Option<Value>, String>> {
    subscribe(move |mut out| async move {
        let config = watcher::Config::default().fields(&with_name(&name));
        let api = api(&client, &resource, namespace.as_deref());
        let mut stream = following(api.clone(), config, POLL_OBJECT).boxed();
        let mut may_list = true;
        // The version of the last state that was sent. A list that is read again has the same one.
        let mut sent: Option<Option<String>> = None;
        // The newest state, when it is not sent yet, and the earliest time to send it.
        let (mut newest, mut next_send) = (None, Instant::now());
        let mut is_listed = false;
        loop {
            let next = if newest.is_none() {
                stream.next().await
            } else {
                // `timeout_at` alone does not end when each event is ready at once.
                let is_due = Instant::now() >= next_send;
                match if is_due { None } else { tokio::time::timeout_at(next_send, stream.next()).await.ok() } {
                    Some(next) => next,
                    None => {
                        let Some(state) = newest.take() else { continue };
                        let version = Option::<Value>::as_ref(&state).map(|object| object.str("/metadata/resourceVersion").to_owned());
                        let is_same = sent.as_ref() == Some(&version) && version.as_deref() != Some("");
                        if !is_same && out.send(Ok(state)).await.is_err() {
                            return;
                        }
                        sent = Some(version);
                        next_send = Instant::now() + BATCH;
                        continue;
                    }
                }
            };
            let state = match next {
                None => return,
                Some(Ok(Event::Init)) => {
                    is_listed = false;
                    continue;
                }
                Some(Ok(Event::InitDone)) if is_listed => continue,
                Some(Ok(Event::InitDone | Event::Delete(_))) => None,
                Some(Ok(Event::InitApply(object) | Event::Apply(object))) => {
                    is_listed = true;
                    let mut value = object.value;
                    // Items of a list come without these two.
                    if let Some(fields) = value.as_object_mut() {
                        fields.insert("apiVersion".into(), resource.api_version.clone().into());
                        fields.insert("kind".into(), resource.kind.clone().into());
                    }
                    Some(value)
                }
                Some(Err(error)) if is_unwatchable(&error) => continue,
                Some(Err(error)) if may_list && code(&error) == Some(403) => {
                    may_list = false;
                    stream = getting(api.clone(), name.clone()).boxed();
                    continue;
                }
                Some(Err(error)) => {
                    // The next state must replace the text of the error.
                    sent = None;
                    // A state after an error would say that all is well.
                    if let Some(state) = newest.take()
                        && out.send(Ok(state)).await.is_err()
                    {
                        return;
                    }
                    if out.send(Err(describe(error))).await.is_err() {
                        return;
                    }
                    continue;
                }
            };
            newest = Some(state);
        }
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::connection::tests::server_with_status;
    use crate::model::Row;
    use crate::shared::Watches;

    #[test]
    fn a_list_skips_the_managed_fields() {
        let mut object = json!({"kind": "Pod", "metadata": {"uid": "u", "managedFields": [{"manager": "m"}], "name": "a"}, "spec": {"managedFields": [1]}});
        let text = object.to_string();
        assert_eq!(serde_json::from_str::<Object>(&text).unwrap().value, object);
        object["metadata"].as_object_mut().unwrap().shift_remove("managedFields");
        let slim: Object<false> = serde_json::from_str(&text).unwrap();
        assert_eq!((slim.value, slim.meta.uid.as_deref()), (object, Some("u")));
        assert_eq!(serde_json::from_str::<Object<false>>("null").unwrap().value, json!({}));
        assert_eq!(serde_json::from_str::<Object<false>>(r#"{"metadata": null}"#).unwrap().value, json!({"metadata": null}));
    }

    fn pod(name: &str, namespace: &str) -> Value {
        json!({"apiVersion": "v1", "kind": "Pod", "metadata": {"name": name, "namespace": namespace, "uid": format!("{namespace}-{name}"), "resourceVersion": "2"}})
    }

    /// Lists one pod for each namespace. `slow` never answers, and `bad` refuses. Then `event` gives the changes.
    fn server(event: impl Fn(usize) -> Option<Duration> + Clone + Send + 'static) -> Client {
        crate::connection::tests::server(move |url| {
            let namespace = url.split('/').nth(4).unwrap_or_default().to_owned();
            if namespace == "slow" {
                return futures::stream::pending().boxed();
            }
            if namespace == "bad" {
                return futures::stream::iter([Err(kube::Error::Api(Box::new(serde_json::from_value(json!({"status": "Failure", "message": "you may not", "reason": "Forbidden", "code": 403})).unwrap())))]).boxed();
            }
            if !url.contains("watch=") {
                let list = json!({"apiVersion": "v1", "kind": "PodList", "metadata": {"resourceVersion": "1"}, "items": [pod("first", &namespace)]});
                return futures::stream::iter([Ok(list.to_string())]).boxed();
            }
            let event = event.clone();
            futures::stream::iter(0..).then(move |i| {
                let (wait, line) = (event(i), format!("{}\n", json!({"type": "MODIFIED", "object": pod("first", &namespace)})));
                async move {
                    match wait {
                        Some(time) if time.is_zero() => {}
                        Some(time) => tokio::time::sleep(time).await,
                        None => std::future::pending().await,
                    }
                    Ok(line)
                }
            }).boxed()
        })
    }

    fn list(client: Client, kind: Arc<Kind>, query: Query) -> Subscription<Update> {
        let row = kind.clone();
        start_list(client, kind, query, false, move |object| row.row(object))
    }

    async fn rows(client: Client, query: Query) -> Option<Vec<Arc<Row>>> {
        crate::shared::rows(Watches::default().open(&client, pods(), query, true, |object| pods().row(object))).await
    }

    fn pods() -> Arc<Kind> {
        crate::kinds::KINDS.iter().find(|k| k.api.kind == "Pod").unwrap().clone()
    }

    fn of(namespaces: &[&str]) -> Query {
        Query { namespaces: namespaces.iter().map(|n| (*n).to_owned()).collect(), ..Query::default() }
    }

    #[test]
    fn changes_without_a_pause() {
        // One pod changes each 50 ms, or all the time.
        for wait in [50, 0] {
            RUNTIME.block_on(async {
                let mut list = list(server(move |_| Some(Duration::from_millis(wait))), pods(), of(&["a"]));
                assert!(matches!(list.updates.next().await, Some(Update::Reset(..))));
                assert!(matches!(list.updates.next().await, Some(Update::Complete)));
                let start = Instant::now();
                assert!(matches!(list.updates.next().await, Some(Update::Change(..))));
                assert!(start.elapsed() < Duration::from_millis(450), "{:?}", start.elapsed());
            });
        }
    }

    #[test]
    fn a_list_is_complete_with_all_namespaces() {
        RUNTIME.block_on(async {
            let quiet = || server(|_| None);
            assert_eq!(rows(quiet(), of(&["a", "b"])).await.unwrap().len(), 2);
            for other in ["slow", "bad"] {
                let mut list = list(quiet(), pods(), of(&["a", other]));
                let mut resets = 0;
                while let Ok(Some(update)) = tokio::time::timeout(Duration::from_millis(400), list.updates.next()).await {
                    match update {
                        Update::Reset(scope, _) => {
                            assert_eq!(scope.as_deref(), Some("a"));
                            resets += 1;
                        }
                        Update::Failed(scope, ..) => assert_eq!((scope.as_deref(), other), (Some("bad"), "bad")),
                        _ => panic!("the list is not complete"),
                    }
                }
                assert_eq!(resets, 1);
            }
            assert!(rows(quiet(), of(&["a", "bad"])).await.is_none());
        });
    }

    fn refusal(code: u16) -> (u16, BoxStream<'static, kube::Result<String>>) {
        let status = json!({"kind": "Status", "apiVersion": "v1", "status": "Failure", "message": format!("no {code}"), "code": code});
        (code, futures::stream::iter([Ok(status.to_string())]).boxed())
    }

    fn answer(parts: Vec<String>) -> (u16, BoxStream<'static, kube::Result<String>>) {
        (200, futures::stream::iter(parts.into_iter().map(Ok)).chain(futures::stream::pending()).boxed())
    }

    fn pod_list(version: usize, pods: &[Value]) -> (u16, BoxStream<'static, kube::Result<String>>) {
        let list = json!({"apiVersion": "v1", "kind": "PodList", "metadata": {"resourceVersion": version.to_string()}, "items": pods});
        (200, futures::stream::iter([Ok(list.to_string())]).boxed())
    }

    #[test]
    fn a_refused_watch_goes_on_by_namespace() {
        // The user may read only the pods of `a`. The answer comes at once, or after the first list.
        for is_late in [false, true] {
            RUNTIME.block_on(async {
                let lists = std::sync::atomic::AtomicUsize::new(0);
                let client = server_with_status(move |url| match (url.contains("/namespaces/"), url.contains("watch=")) {
                    (false, false) if is_late && lists.fetch_add(1, std::sync::atomic::Ordering::Relaxed) == 0 => pod_list(1, &[pod("old", "a"), pod("old", "b")]),
                    (false, false) => refusal(403),
                    (false, true) => refusal(410),
                    (true, false) => pod_list(2, &[pod("new", "a")]),
                    (true, true) => answer(Vec::new()),
                });
                let mut list = list(client, pods(), Query { fallback: vec!["a".into()], ..Query::default() });
                let (mut items, mut complete) = (Items::default(), 0);
                while let Ok(Some(update)) = tokio::time::timeout(Duration::from_secs(2), list.updates.next()).await {
                    complete += usize::from(matches!(update, Update::Complete));
                    // The error of the watch is on the screen until the lists of the namespaces come.
                    _ = items.apply(update);
                    if complete == 1 + usize::from(is_late) {
                        break;
                    }
                }
                // The rows of `b` are gone, because nobody can keep them up to date.
                assert_eq!(items.iter().map(|r| r.uid.to_string()).collect::<Vec<_>>(), ["a-new"]);
            });
        }
    }

    #[test]
    fn a_list_without_the_right_to_watch_is_read_again() {
        // The answer comes as a status or as an event.
        for as_event in [false, true] {
            RUNTIME.block_on(async {
                let watches = Arc::new(std::sync::atomic::AtomicUsize::new(0));
                let (lists, asked) = (std::sync::atomic::AtomicUsize::new(0), watches.clone());
                let client = server_with_status(move |url| {
                    if url.contains("watch=") {
                        asked.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        return if as_event { answer(vec![format!("{}\n", json!({"type": "ERROR", "object": {"status": "Failure", "message": "no", "reason": "Forbidden", "code": 403}}))]) } else { refusal(403) };
                    }
                    let n = lists.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    pod_list(n + 1, &[pod("same", "a"), pod(&format!("p{n}"), "a")])
                });
                let watch = Watches::default();
                let query = Query { fallback: vec!["a".into()], ..Query::default() };
                let open = || watch.open(&client, pods(), query.clone(), false, |object| pods().row(object));
                let (mut reader, mut items, mut polled) = (open(), Items::default(), false);
                let third = async {
                    while items.get("a-p2").is_none() {
                        let update = reader.next().await;
                        polled |= matches!(update, Update::Polled);
                        // No error reaches the user.
                        items.apply(update).unwrap();
                    }
                };
                tokio::time::timeout(Duration::from_secs(5), third).await.unwrap();
                assert!(polled && items.len() == 2);
                // The refused request does not come again and again.
                assert_eq!(watches.load(std::sync::atomic::Ordering::Relaxed), 1);
                // A late reader knows it too.
                let mut late = open();
                let mark = async { while !matches!(late.next().await, Update::Polled) {} };
                tokio::time::timeout(Duration::from_secs(1), mark).await.unwrap();
            });
        }
    }

    #[test]
    fn an_open_object_needs_only_one_right() {
        // The user may only list, or only get.
        for may_list in [true, false] {
            RUNTIME.block_on(async {
                let reads = std::sync::atomic::AtomicUsize::new(0);
                let client = server_with_status(move |url| {
                    let is_list = !url.contains("/pods/p");
                    if is_list != may_list || url.contains("watch=") {
                        return refusal(403);
                    }
                    // The object changes after the third read, and then it is gone.
                    let object = |version: &str| {
                        let mut pod = pod("p", "a");
                        pod["metadata"]["resourceVersion"] = version.into();
                        pod
                    };
                    let state = match reads.fetch_add(1, std::sync::atomic::Ordering::Relaxed) {
                        0..3 => Some(object("1")),
                        3 => Some(object("2")),
                        _ => None,
                    };
                    match state {
                        state if is_list => pod_list(1, state.as_slice()),
                        Some(object) => (200, futures::stream::iter([Ok(object.to_string())]).boxed()),
                        None => refusal(404),
                    }
                });
                let mut open = object(client, pods().api.clone(), Some("a".into()), "p".into());
                let mut seen = Vec::new();
                while seen.len() < 3 {
                    let state = tokio::time::timeout(Duration::from_secs(5), open.updates.next()).await.unwrap().unwrap().unwrap();
                    seen.push(state.map(|o| o.str("/metadata/resourceVersion").to_owned()));
                }
                assert_eq!(seen, [Some("1".into()), Some("2".into()), None], "{may_list}");
            });
        }
    }

    /// Refuses the version of the first list with HTTP 410.
    fn forgetful() -> Client {
        let lists = std::sync::atomic::AtomicUsize::new(0);
        server_with_status(move |url| {
            if !url.contains("watch=") {
                let n = lists.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                return pod_list(n, &[pod(&format!("p{n}"), "a")]);
            }
            if url.contains("resourceVersion=1") { refusal(410) } else { answer(Vec::new()) }
        })
    }

    #[test]
    fn an_old_version_starts_a_new_list() {
        RUNTIME.block_on(async {
            let mut list = list(forgetful(), pods(), Query::default());
            let mut items = Items::default();
            let new = async {
                while items.get("a-p2").is_none() {
                    // The text of the error is there until the new list comes.
                    let _ = items.apply(list.updates.next().await.unwrap());
                }
            };
            tokio::time::timeout(Duration::from_secs(10), new).await.unwrap();
            assert_eq!((items.len(), items.error()), (1, None));

            let mut open = object(forgetful(), pods().api.clone(), Some("a".into()), "p".into());
            let new = async { while !matches!(open.updates.next().await.unwrap(), Ok(Some(o)) if o.str("/metadata/uid") == "a-p2") {} };
            tokio::time::timeout(Duration::from_secs(10), new).await.unwrap();
        });
    }

    #[test]
    fn an_open_object_comes_at_once_and_then_not_too_often() {
        RUNTIME.block_on(async {
            // A hundred changes at once, then a deletion.
            let client = server_with_status(|url| {
                if !url.contains("watch=") {
                    return pod_list(1, &[pod("0", "a")]);
                }
                let event = |kind: &str, name: String| format!("{}\n", json!({"type": kind, "object": pod(&name, "a")}));
                answer((1..=100).map(|n| event("MODIFIED", n.to_string())).chain([event("DELETED", "100".into())]).collect())
            });
            let start = Instant::now();
            let mut open = object(client, pods().api.clone(), Some("a".into()), "0".into());
            assert!(matches!(open.updates.next().await, Some(Ok(Some(o))) if o.str("/metadata/name") == "0"));
            assert!(start.elapsed() < Duration::from_millis(450), "{:?}", start.elapsed());
            let mut count = 0;
            while let Some(Ok(Some(_))) = open.updates.next().await {
                count += 1;
            }
            assert!(count < 10, "{count}");
        });
    }
}
