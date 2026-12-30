//! Where the role of the user allows to read lists. Namespaces that it does not allow stay hidden, and the page of such a kind says that the access is denied.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::time::Duration;

use futures::StreamExt;
use k8s_openapi::api::authorization::v1::{
    ResourceAttributes, ResourceRule, SelfSubjectAccessReview, SelfSubjectAccessReviewSpec, SelfSubjectRulesReview, SelfSubjectRulesReviewSpec, SubjectAccessReviewStatus,
};
use kube::api::{ApiResource, PostParams};
use kube::{Api, Client};
use tokio::time::Instant;

use crate::Result;
use crate::cluster::{optional, timed};
use crate::connection::Connection;

/// How many requests run at the same time.
const AT_ONCE: usize = 16;

/// The most questions about the kinds that are not `MAIN`.
const QUESTIONS: usize = 1000;

/// The user waits this long for the first answers. The others come later, see `Check`.
pub(crate) const WAIT: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 3 });

/// The kinds that most roles in a namespace allow. The questions about them come first.
const MAIN: [(&str, &str); 5] = [("", "pods"), ("apps", "deployments"), ("", "configmaps"), ("", "services"), ("", "secrets")];

/// The right to list one of these in the whole cluster opens all namespaces. Many roles allow another kind there, such as the services or the events, and the work of the user is still only in a few.
const WORK: [(&str, &str); 2] = [("", "pods"), ("apps", "deployments")];

/// The group and the plural name of a kind.
type Name = (String, String);

fn name(api: &ApiResource) -> Name {
    (api.group.clone(), api.plural.clone())
}

/// Where the user may list a kind. A kind without a place is not allowed.
#[derive(Clone, Debug, PartialEq)]
enum Place {
    Everywhere,
    /// The server could not tell, so the list itself will.
    Unknown,
    In(BTreeSet<String>),
}

#[derive(Clone, Debug, Default)]
struct Known {
    lists: HashMap<Name, Place>,
    /// The kinds that the role surely allows nowhere, also when more answers can come.
    refused: HashSet<Name>,
    /// The kinds of which the user may read single objects.
    gets: HashSet<Name>,
    /// The namespaces where the role allows more than in the whole cluster. `None` when all of them show.
    shown: Option<BTreeSet<String>>,
    /// The namespaces from the settings. They always show.
    named: BTreeSet<String>,
    /// How many namespaces are checked, and how many there are.
    checked: (usize, usize),
    /// More answers can come, so a kind or a namespace that is not here can still show.
    is_open: bool,
}

/// Without `Known` the user may read all, or nobody asked. Then a list shows the error of the server.
#[derive(Clone, Debug, Default)]
pub struct Access(Option<Known>);

/// The rules of the user in one namespace.
#[derive(Default)]
struct Rules {
    rules: Vec<ResourceRule>,
    /// `false` when an authorizer could not tell its rules. A webhook never can.
    complete: bool,
}

impl Rules {
    fn allow(&self, verb: &str, (group, resource): &Name) -> bool {
        let has = |list: &Option<Vec<String>>, item: &str| list.as_ref().is_none_or(|l| l.iter().any(|x| x == "*" || x == item));
        // A rule for some names does not allow a whole list.
        let whole = |rule: &ResourceRule| verb != "list" || rule.resource_names.as_ref().is_none_or(Vec::is_empty);
        self.rules.iter().any(|rule| has(&rule.api_groups, group) && has(&rule.resources, resource) && rule.verbs.iter().any(|v| v == "*" || v == verb) && whole(rule))
    }
}

/// Asks the API server about one right. `None` when it cannot tell.
pub(crate) async fn may(client: &Client, right: ResourceAttributes) -> Result<Option<bool>> {
    let spec = SelfSubjectAccessReviewSpec { resource_attributes: Some(right), ..Default::default() };
    let review = SelfSubjectAccessReview { spec, ..Default::default() };
    let answer = timed(Api::<SelfSubjectAccessReview>::all(client.clone()).create(&PostParams::default(), &review)).await?;
    Ok(match answer.status {
        Some(SubjectAccessReviewStatus { allowed: true, .. }) => Some(true),
        // An authorizer that failed can be the one that allows it.
        Some(SubjectAccessReviewStatus { evaluation_error: Some(error), .. }) if !error.is_empty() => None,
        Some(_) => Some(false),
        None => None,
    })
}

fn listing((group, resource): &Name, namespace: Option<&str>) -> ResourceAttributes {
    ResourceAttributes {
        verb: Some("list".into()),
        group: Some(group.clone()).filter(|g| !g.is_empty()),
        resource: Some(resource.clone()),
        namespace: namespace.map(Into::into),
        ..Default::default()
    }
}

async fn rules(client: &Client, namespace: String) -> Result<Rules> {
    let spec = SelfSubjectRulesReviewSpec { namespace: Some(namespace) };
    let review = SelfSubjectRulesReview { spec, ..Default::default() };
    let answer = timed(Api::<SelfSubjectRulesReview>::all(client.clone()).create(&PostParams::default(), &review)).await?;
    Ok(answer.status.map(|s| Rules { rules: s.resource_rules, complete: !s.incomplete }).unwrap_or_default())
}

/// A question to the server. The numbers are places in `Check::kinds` and `Check::names`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Question {
    /// All that the user may do in a namespace.
    Rules(usize),
    /// The list of a kind in the whole cluster.
    Whole(usize),
    /// The list of a kind in a namespace.
    In(usize, usize),
}

enum Answer {
    Rules(Rules),
    Right(Option<bool>),
}

/// What the rules of a namespace say about each kind.
struct Told {
    lists: Vec<bool>,
    complete: bool,
}

/// Finds where the user may list each kind. It keeps the answers, so it can stop at any time and go on later.
///
/// The rules of a namespace tell about all kinds at once. Where they are not complete, for example on EKS, single questions follow.
pub(crate) struct Check {
    client: Client,
    connection: Connection,
    /// A request that fails is an error. Without it the kind stays visible.
    pub(crate) strict: bool,
    /// Each kind and whether it is in namespaces. The kinds of `MAIN` come first.
    kinds: Vec<(Name, bool)>,
    /// How many of `kinds` are main ones.
    main: usize,
    names: Vec<String>,
    named: BTreeSet<String>,
    told: Vec<Option<Told>>,
    gets: HashSet<Name>,
    /// The kinds that a namespace surely refuses. Its rules contain those for the whole cluster, so such a kind is not open everywhere.
    refused: Vec<bool>,
    /// The answers. `None` inside means that the server could not tell.
    answers: HashMap<Question, Option<bool>>,
}

impl Check {
    /// `None` when the user may read all.
    pub(crate) async fn start(client: &Client, connection: &Connection, names: Vec<String>, named: BTreeSet<String>, kinds: &[(ApiResource, bool)], strict: bool) -> Result<Option<Self>> {
        if optional(may(client, listing(&("*".into(), "*".into()), None)).await, strict)?.flatten() == Some(true) {
            return Ok(None);
        }
        let mut seen = HashSet::new();
        let mut kinds: Vec<_> = kinds.iter().map(|(api, namespaced)| (name(api), *namespaced)).filter(|(kind, _)| seen.insert(kind.clone())).collect();
        let is_main = |kind: &Name| MAIN.contains(&(kind.0.as_str(), kind.1.as_str()));
        kinds.sort_by_key(|(kind, _)| !is_main(kind));
        Ok(Some(Self {
            client: client.clone(),
            connection: connection.clone(),
            strict,
            main: kinds.iter().filter(|(kind, _)| is_main(kind)).count(),
            told: names.iter().map(|_| None).collect(),
            refused: vec![false; kinds.len()],
            kinds,
            names,
            named,
            gets: HashSet::new(),
            answers: HashMap::new(),
        }))
    }

    /// `None` when the server did not tell yet, or cannot.
    fn everywhere(&self, kind: usize) -> Option<bool> {
        if self.refused.get(kind) == Some(&true) { Some(false) } else { self.answers.get(&Question::Whole(kind)).copied().flatten() }
    }

    /// The rules allow it, or a single answer does. `None` when neither tells.
    fn allows(&self, kind: usize, namespace: usize) -> Option<bool> {
        let told = self.told.get(namespace)?.as_ref()?;
        match told.lists.get(kind) {
            Some(true) => Some(true),
            _ if told.complete => Some(false),
            _ => self.answers.get(&Question::In(kind, namespace)).copied().flatten(),
        }
    }

    /// Whether only a single question can tell.
    fn needs(&self, kind: usize, namespace: usize) -> bool {
        self.told.get(namespace).and_then(Option::as_ref).is_some_and(|told| !told.complete && told.lists.get(kind) == Some(&false))
    }

    /// The same, and nobody asked it.
    fn is_open(&self, kind: usize, namespace: usize) -> bool {
        self.needs(kind, namespace) && !self.answers.contains_key(&Question::In(kind, namespace))
    }

    /// The kinds of `range` that the role allows at most in some namespaces.
    fn by_namespace(&self, range: std::ops::Range<usize>) -> Vec<usize> {
        range.filter(|kind| self.kinds.get(*kind).is_some_and(|(_, namespaced)| *namespaced) && self.everywhere(*kind) == Some(false)).collect()
    }

    /// The next questions, the most important ones first. The answers to them decide what else to ask.
    fn questions(&self, focus: Option<usize>) -> Vec<Question> {
        let rules = |count: usize| self.told.iter().enumerate().take(count).filter(|(_, told)| told.is_none()).map(|(n, _)| Question::Rules(n)).collect::<Vec<_>>();
        // The rules of a few namespaces often answer the questions about the whole cluster.
        let first = rules(AT_ONCE);
        if !first.is_empty() {
            return first;
        }
        // shortcut: questions after the first 1000 stay open, and such a kind is shown. Ask by group if a role needs more of them.
        let whole = (0..self.kinds.len()).filter(|kind| self.refused.get(*kind) == Some(&false)).take(QUESTIONS).map(Question::Whole);
        let whole: Vec<_> = whole.filter(|question| !self.answers.contains_key(question)).collect();
        if !whole.is_empty() {
            return whole;
        }
        let rest = rules(usize::MAX);
        if !rest.is_empty() {
            return rest;
        }
        let all = 0..self.names.len();
        let in_all = |kinds: Vec<usize>| all.clone().flat_map(|n| kinds.iter().map(move |kind| (*kind, n)).collect::<Vec<_>>()).filter(|(kind, n)| self.is_open(*kind, *n)).map(|(kind, n)| Question::In(kind, n)).collect::<Vec<_>>();
        // The user looks at this kind now.
        let open = in_all(focus.map(|kind| self.by_namespace(kind..kind + 1)).unwrap_or_default());
        if !open.is_empty() {
            return open;
        }
        // The main kinds decide which namespaces show.
        let main = in_all(self.by_namespace(0..self.main));
        if !main.is_empty() {
            return main;
        }
        // shortcut: the same limit. Another kind gets all its answers when the user opens it.
        let mut order: Vec<_> = all.collect();
        order.sort_by_cached_key(|n| !(0..self.main).any(|kind| self.allows(kind, *n) == Some(true)));
        let others = self.by_namespace(self.main..self.kinds.len());
        let single = order.iter().flat_map(|n| others.iter().map(move |kind| (*kind, *n))).filter(|(kind, n)| self.needs(*kind, *n)).take(QUESTIONS).map(|(kind, n)| Question::In(kind, n));
        single.filter(|question| !self.answers.contains_key(question)).collect()
    }

    fn place(&self, api: Option<&ApiResource>) -> Option<usize> {
        let wanted = name(api?);
        self.kinds.iter().position(|(kind, _)| *kind == wanted)
    }

    /// Whether there is something to ask. `focus` is the kind that the user looks at.
    pub(crate) fn is_needed(&self, focus: Option<&ApiResource>) -> bool {
        !self.questions(self.place(focus)).is_empty()
    }

    /// Asks until the end, or starts no new question after `end`. The requests on their way still finish, or a slow server would never tell anything.
    /// One question always starts, or a slow computer would never come to an end.
    /// `false` means that the connection is lost. Then the questions without an answer stay for the next time.
    pub(crate) async fn run(&mut self, focus: Option<&ApiResource>, end: Option<Instant>) -> Result<bool> {
        let focus = self.place(focus);
        let is_time = || end.is_none_or(|end| Instant::now() < end);
        let mut has_started = false;
        loop {
            let questions = self.questions(focus);
            if questions.is_empty() || has_started && !is_time() {
                return Ok(true);
            }
            let number = self.connection.number();
            let client = self.client.clone();
            let requests: Vec<_> = questions.into_iter().filter_map(|question| Some((question, self.request(question)?))).collect();
            let one = |(question, (kind, namespace)): (Question, (Option<Name>, Option<String>))| {
                let client = client.clone();
                async move {
                    let answer = match kind {
                        None => rules(&client, namespace.unwrap_or_default()).await.map(Answer::Rules),
                        Some(kind) => may(&client, listing(&kind, namespace.as_deref())).await.map(Answer::Right),
                    };
                    (question, answer)
                }
            };
            let mut all = futures::stream::iter(requests).take_while(|_| std::future::ready(!std::mem::replace(&mut has_started, true) || is_time())).map(one).buffer_unordered(AT_ONCE);
            let mut failed = Vec::new();
            while let Some((question, answer)) = all.next().await {
                match optional(answer, true) {
                    Ok(answer) => self.note(question, answer),
                    Err(error) if self.strict => return Err(error),
                    Err(_) => failed.push(question),
                }
            }
            if !failed.is_empty() {
                // Only a server that works can say that it does not know. After a loss all the other namespaces would show.
                if self.connection.check().await.is_err() || self.connection.number() != number {
                    return Ok(false);
                }
                failed.into_iter().for_each(|question| self.note(question, None));
            }
        }
    }

    /// `None` means that the server cannot tell.
    fn note(&mut self, question: Question, answer: Option<Answer>) {
        match (question, answer) {
            (Question::Rules(n), Some(Answer::Rules(rules))) => self.tell(n, &rules),
            (Question::Rules(n), _) => self.tell(n, &Rules::default()),
            (_, Some(Answer::Right(answer))) => _ = self.answers.insert(question, answer),
            _ => _ = self.answers.insert(question, None),
        }
    }

    /// The kind and the namespace of a question. The rules have no kind.
    fn request(&self, question: Question) -> Option<(Option<Name>, Option<String>)> {
        let kind = |kind: usize| self.kinds.get(kind).map(|(kind, _)| kind.clone());
        Some(match question {
            Question::Rules(n) => (None, Some(self.names.get(n)?.clone())),
            Question::Whole(k) => (Some(kind(k)?), None),
            Question::In(k, n) => (Some(kind(k)?), Some(self.names.get(n)?.clone())),
        })
    }

    fn tell(&mut self, namespace: usize, rules: &Rules) {
        let lists: Vec<_> = self.kinds.iter().map(|(kind, _)| rules.allow("list", kind)).collect();
        for (refused, allowed) in self.refused.iter_mut().zip(&lists) {
            *refused |= rules.complete && !allowed;
        }
        self.gets.extend(self.kinds.iter().filter(|(kind, _)| rules.allow("get", kind)).map(|(kind, _)| kind.clone()));
        if let Some(told) = self.told.get_mut(namespace) {
            *told = Some(Told { lists, complete: rules.complete });
        }
    }

    /// What the answers of now say. What has no answer yet is hidden. What the server cannot tell shows.
    pub(crate) fn access(&self) -> Access {
        let is_open = self.is_needed(None);
        let main = self.by_namespace(0..self.main);
        // The server had its chance to tell about the whole cluster.
        let is_asked = |kind: usize| self.everywhere(kind).is_some() || self.answers.contains_key(&Question::Whole(kind));
        let is_ready = (0..self.main).all(is_asked);
        let is_checked = |n: usize| is_ready && self.told.get(n).is_some_and(Option::is_some) && !main.iter().any(|kind| self.is_open(*kind, n));
        let all = || (0..self.names.len()).zip(&self.names);
        // What the role allows in the whole cluster, or perhaps there, says nothing about one namespace.
        let own: Vec<_> = (0..self.kinds.len()).filter(|kind| self.kinds.get(*kind).is_some_and(|(_, namespaced)| *namespaced) && (self.everywhere(*kind) == Some(false) || *kind < self.main && is_asked(*kind) && self.everywhere(*kind).is_none())).collect();
        let is_shown = |n: usize| {
            // Without any answer about a main kind the server cannot tell. A refusal of another kind does not tell enough.
            let is_unknown = || is_checked(n) && !own.iter().any(|kind| *kind < self.main && self.allows(*kind, n).is_some());
            own.iter().any(|kind| self.allows(*kind, n) == Some(true)) || is_unknown()
        };
        let shown: BTreeSet<_> = all().filter(|(n, _)| is_shown(*n)).map(|(_, name)| name.clone()).collect();
        let is_wide = |all: bool| self.kinds.iter().enumerate().any(|(ix, (kind, namespaced))| *namespaced && (all || WORK.contains(&(kind.0.as_str(), kind.1.as_str()))) && self.everywhere(ix) == Some(true));
        // Without a namespace of its own the user would see nothing, so then each kind opens all. Before the end of the check nobody knows that.
        let shown = Some(shown).filter(|shown| !is_wide(shown.is_empty() && !is_open));

        let (mut lists, mut refused) = (HashMap::new(), HashSet::new());
        for (ix, (kind, namespaced)) in self.kinds.iter().enumerate() {
            let place = match self.everywhere(ix) {
                Some(true) => Place::Everywhere,
                None => Place::Unknown,
                Some(false) if !namespaced => Place::In(BTreeSet::new()),
                Some(false) => Place::In(all().filter(|(n, name)| self.allows(ix, *n).unwrap_or_else(|| {
                    // The server could not tell, or there were too many questions.
                    let is_asked = self.answers.contains_key(&Question::In(ix, *n));
                    (is_asked || !is_open) && shown.as_ref().is_none_or(|shown| shown.contains(*name))
                })).map(|(_, name)| name.clone()).collect()),
            };
            if place != Place::In(BTreeSet::new()) {
                lists.insert(kind.clone(), place);
            } else if !namespaced || all().all(|(n, _)| self.allows(ix, n) == Some(false)) {
                refused.insert(kind.clone());
            }
        }
        let checked = (all().filter(|(n, _)| is_checked(*n)).count(), self.names.len());
        Access(Some(Known { lists, refused, gets: self.gets.clone(), shown, named: self.named.clone(), checked, is_open }))
    }
}

impl Access {
    /// Whether each kind is only in some namespaces, so that Rens has to know their names.
    pub(crate) fn is_by_namespace(&self) -> bool {
        self.0.as_ref().is_some_and(|known| known.shown.is_some())
    }

    /// How many namespaces are checked, and how many there are. `None` after the check.
    pub(crate) fn checking(&self) -> Option<(usize, usize)> {
        self.0.as_ref().filter(|known| known.is_open).map(|known| known.checked)
    }

    pub(crate) fn may_list(&self, api: &ApiResource) -> bool {
        self.0.as_ref().is_none_or(|known| known.lists.contains_key(&name(api)))
    }

    /// Whether the role allows this kind nowhere, and no late answer can change that.
    pub(crate) fn is_refused(&self, api: &ApiResource) -> bool {
        self.0.as_ref().is_some_and(|known| !known.lists.contains_key(&name(api)) && (!known.is_open || known.refused.contains(&name(api))))
    }

    /// Whether the user may read single objects of this kind in some place.
    pub(crate) fn may_get(&self, api: &ApiResource) -> bool {
        self.0.as_ref().is_none_or(|known| known.gets.contains(&name(api)))
    }

    /// Whether the user can see something in this namespace. A namespace that is new here is for the next check.
    pub(crate) fn shows(&self, namespace: &str) -> bool {
        self.0.as_ref().is_none_or(|known| known.named.contains(namespace) || known.shown.as_ref().is_none_or(|shown| shown.contains(namespace)))
    }

    /// Whether the list of this kind can have objects of this namespace.
    pub(crate) fn shows_in(&self, api: &ApiResource, namespace: &str) -> bool {
        let Some(known) = &self.0 else { return true };
        match known.lists.get(&name(api)) {
            _ if known.named.contains(namespace) => true,
            Some(Place::Everywhere) => true,
            Some(Place::In(names)) => names.contains(namespace),
            Some(Place::Unknown) | None => self.shows(namespace),
        }
    }

    /// Those of `selected` where the user may list the kind. An empty list means the whole cluster, and `None` means nowhere.
    pub(crate) fn narrow(&self, api: &ApiResource, selected: &[String]) -> Option<Vec<String>> {
        let Some(known) = &self.0 else { return Some(selected.to_vec()) };
        let shown: BTreeSet<_>;
        let names = match (known.lists.get(&name(api))?, &known.shown) {
            (Place::In(names), _) => names,
            (Place::Unknown, Some(own)) => {
                shown = own | &known.named;
                &shown
            }
            (Place::Everywhere, _) | (Place::Unknown, None) => return Some(selected.to_vec()),
        };
        let left: Vec<_> = if selected.is_empty() { names.iter().cloned().collect() } else { selected.iter().filter(|n| names.contains(*n)).cloned().collect() };
        Some(left).filter(|left| !left.is_empty())
    }

    /// The same for a page with many kinds: without a choice of the user it has only the namespaces that `shows` allows.
    pub(crate) fn narrow_own(&self, api: &ApiResource, selected: &[String]) -> Option<Vec<String>> {
        match self.0.as_ref().and_then(|known| Some(known.shown.as_ref()? | &known.named)) {
            Some(own) if selected.is_empty() => self.narrow(api, &Some(own).filter(|own| !own.is_empty())?.into_iter().collect::<Vec<_>>()),
            _ => self.narrow(api, selected),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use serde_json::{Value, json};

    use super::*;
    use crate::cluster::RUNTIME;
    use crate::json::Json;
    use crate::kinds::KINDS;

    /// A server that answers only questions about rights. `rules` gets a namespace. `may` gets a verb, a resource and a namespace, and `None` is an error.
    fn server(rules: impl Fn(&str) -> Value + Clone + Send + Sync + 'static, may: impl Fn(&str, &str, &str) -> Option<bool> + Clone + Send + Sync + 'static) -> (Client, Arc<AtomicUsize>) {
        let count = Arc::new(AtomicUsize::new(0));
        let asked = count.clone();
        let service = tower::service_fn(move |request: http::Request<kube::client::Body>| {
            let (rules, may, asked) = (rules.clone(), may.clone(), asked.clone());
            async move {
                let failure = || {
                    let status = json!({"kind": "Status", "apiVersion": "v1", "status": "Failure", "message": "no", "code": 500});
                    Ok(http::Response::builder().status(500).body(kube::client::Body::from(status.to_string().into_bytes())).unwrap())
                };
                if request.uri().path() == "/version" {
                    return failure();
                }
                let is_rules = request.uri().path().ends_with("selfsubjectrulesreviews");
                let body: Value = serde_json::from_slice(&request.into_body().collect_bytes().await.unwrap()).unwrap();
                let status = if is_rules {
                    rules(body.str("/spec/namespace"))
                } else {
                    asked.fetch_add(1, Ordering::Relaxed);
                    let of = |field| body.str(&format!("/spec/resourceAttributes/{field}"));
                    match may(of("verb"), of("resource"), of("namespace")) {
                        Some(allowed) => json!({"allowed": allowed}),
                        None => return failure(),
                    }
                };
                let kind = if is_rules { "SelfSubjectRulesReview" } else { "SelfSubjectAccessReview" };
                let answer = json!({"apiVersion": "authorization.k8s.io/v1", "kind": kind, "spec": {}, "status": status});
                Ok::<_, std::convert::Infallible>(http::Response::new(kube::client::Body::from(answer.to_string().into_bytes())))
            }
        });
        let _context = RUNTIME.enter();
        (Client::new(service, "default"), count)
    }

    fn rule(resources: &[&str], verbs: &[&str]) -> Value {
        json!({"apiGroups": ["*"], "resources": resources, "verbs": verbs})
    }

    fn told(rules: &[Value], incomplete: bool) -> Value {
        json!({"resourceRules": rules, "nonResourceRules": [], "incomplete": incomplete})
    }

    fn api(kind: &str) -> ApiResource {
        KINDS.iter().find(|k| k.api.kind == kind).unwrap().api.clone()
    }

    /// The same server, but a question about a right never gets an answer while `hangs` says so. It gets a resource and a namespace.
    fn slow(client: Client, hangs: impl Fn(&str, &str) -> bool + Clone + Send + Sync + 'static) -> Client {
        let service = tower::service_fn(move |request: http::Request<kube::client::Body>| {
            let (client, hangs) = (client.clone(), hangs.clone());
            async move {
                let (parts, body) = request.into_parts();
                let bytes = body.collect_bytes().await.unwrap();
                let body: Value = serde_json::from_slice(&bytes).unwrap_or_default();
                if body.get("spec").is_some_and(|spec| spec.get("resourceAttributes").is_some()) && hangs(body.str("/spec/resourceAttributes/resource"), body.str("/spec/resourceAttributes/namespace")) {
                    std::future::pending::<()>().await;
                }
                client.send(http::Request::from_parts(parts, bytes.to_vec().into())).await
            }
        });
        let _context = RUNTIME.enter();
        Client::new(service, "default")
    }

    fn all_kinds() -> Vec<(ApiResource, bool)> {
        KINDS.iter().map(|k| (k.api.clone(), k.namespaced)).collect()
    }

    /// A few kinds are enough for most tests.
    fn some_kinds() -> Vec<(ApiResource, bool)> {
        all_kinds().into_iter().filter(|(api, _)| ["Pod", "Secret", "Node", "ConfigMap", "Event"].contains(&&*api.kind)).collect()
    }

    fn start(client: &Client, namespaces: &[String], kinds: &[(ApiResource, bool)]) -> Option<Check> {
        RUNTIME.block_on(Check::start(client, &crate::connection::tests::connection(client.clone()), namespaces.to_vec(), BTreeSet::new(), kinds, false)).unwrap()
    }

    /// The access after all answers.
    fn load_all(client: &Client, namespaces: &[String], kinds: &[(ApiResource, bool)]) -> Access {
        let Some(mut check) = start(client, namespaces, kinds) else { return Access::default() };
        RUNTIME.block_on(check.run(None, None)).unwrap();
        let access = check.access();
        assert_eq!(access.checking(), None);
        access
    }

    fn load(client: &Client, namespaces: &[&str]) -> Access {
        load_all(client, &namespaces.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>(), &some_kinds())
    }

    /// The names from `n0` on.
    fn many(count: usize) -> Vec<String> {
        (0..count).map(|n| format!("n{n}")).collect()
    }

    fn places(access: &Access, kind: &str, selected: &[&str]) -> Option<Vec<String>> {
        access.narrow(&api(kind), &selected.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>())
    }

    fn own_places(access: &Access, kind: &str) -> Option<Vec<String>> {
        access.narrow_own(&api(kind), &[])
    }

    #[test]
    fn a_user_who_may_read_all_gets_one_question() {
        let (client, count) = server(|_| panic!("no need to ask for rules"), |_, resource, _| Some(resource == "*"));
        let access = load(&client, &["a"]);
        assert_eq!(count.load(Ordering::Relaxed), 1);
        assert!(access.may_list(&api("Node")) && access.shows("new"));
        assert_eq!(places(&access, "Pod", &[]), Some(Vec::new()));
    }

    #[test]
    fn a_role_opens_only_its_own_namespaces() {
        // All in `a`, the pods in `b`, one secret by its name in `c`, and nothing in `d`.
        let rules = |namespace: &str| match namespace {
            "a" => told(&[rule(&["*"], &["*"])], false),
            "b" => told(&[rule(&["pods"], &["get", "list"])], false),
            "c" => told(&[json!({"apiGroups": [""], "resources": ["secrets"], "verbs": ["get", "list"], "resourceNames": ["one"]})], false),
            _ => told(&[], false),
        };
        let (client, count) = server(rules, |_, _, _| Some(false));
        let access = load(&client, &["a", "b", "c", "d"]);
        // The rules told all.
        assert_eq!(count.load(Ordering::Relaxed), 1);
        assert_eq!(places(&access, "Pod", &[]), Some(vec!["a".into(), "b".into()]));
        assert_eq!(places(&access, "Pod", &["b", "d"]), Some(vec!["b".into()]));
        // Never an empty list here, because that is the whole cluster.
        assert_eq!(places(&access, "Pod", &["c", "d"]), None);
        assert_eq!(places(&access, "Secret", &[]), Some(vec!["a".into()]));
        // A role in a namespace does not open the kinds of the cluster.
        assert!(!access.may_list(&api("Node")) && access.may_get(&api("Secret")));
        assert_eq!(["a", "b", "c", "d"].map(|n| access.shows(n)), [true, true, false, false]);
        // With `a` alone the rules look like those of an administrator, so the server must tell.
        let access = load(&client, &["a"]);
        assert!(!access.may_list(&api("Node")));
        assert_eq!(places(&access, "Pod", &[]), Some(vec!["a".into()]));
    }

    #[test]
    fn a_kind_of_the_whole_cluster_shows_all_namespaces() {
        let (client, _) = server(|_| told(&[rule(&["pods", "nodes"], &["list"])], false), |_, resource, _| Some(resource == "pods"));
        let access = load(&client, &["a", "b"]);
        assert_eq!(places(&access, "Pod", &[]), Some(Vec::new()));
        assert!(access.shows("a") && access.shows("new") && !access.may_list(&api("Node")) && !access.may_list(&api("Secret")));
        // The right to read the nodes shows no namespace.
        let (client, _) = server(|_| told(&[rule(&["nodes"], &["list"])], false), |_, resource, _| Some(resource == "nodes"));
        let access = load(&client, &["a"]);
        assert!(access.may_list(&api("Node")) && !access.shows("a"));
    }

    #[test]
    fn rules_that_are_not_complete_need_questions() {
        let (client, _) = server(|_| told(&[], true), |_, resource, namespace| Some((resource, namespace) == ("pods", "a")));
        let access = load(&client, &["a", "b"]);
        assert_eq!(places(&access, "Pod", &[]), Some(vec!["a".into()]));
        assert!(!access.may_list(&api("Secret")) && access.shows("a") && !access.shows("b"));
    }

    #[test]
    fn a_kind_without_an_answer_shows_only_in_the_namespaces_of_the_user() {
        // The pods only in `a`, and never an answer about the config maps in a namespace.
        let (client, _) = server(|_| told(&[], true), |_, resource, namespace| (resource != "configmaps" || namespace.is_empty()).then_some((resource, namespace) == ("pods", "a")));
        let access = load(&client, &["a", "b"]);
        assert!(access.shows("a") && !access.shows("b"));
        assert_eq!(places(&access, "ConfigMap", &[]), Some(vec!["a".into()]));
    }

    #[test]
    fn a_small_right_in_the_whole_cluster_opens_no_namespace() {
        let events = || rule(&["events"], &["list"]);
        let rules = move |namespace: &str| if namespace == "a" { told(&[events(), rule(&["pods"], &["list"])], false) } else { told(&[events()], false) };
        let (client, _) = server(rules, |_, resource, namespace| Some(resource == "events" && namespace.is_empty()));
        let mut access = load(&client, &["a", "b"]);
        assert!(access.shows("a") && !access.shows("b") && access.may_list(&api("Event")));
        // The page of the events has the whole cluster. A page with many kinds has only `a`.
        assert_eq!(places(&access, "Event", &[]), Some(Vec::new()));
        assert_eq!(places(&access, "Event", &["b"]), Some(vec!["b".into()]));
        assert!(access.shows_in(&api("Event"), "b") && !access.shows_in(&api("Pod"), "b"));
        assert_eq!(own_places(&access, "Event"), Some(vec!["a".into()]));
        assert_eq!(places(&access, "Pod", &["b"]), None);
        // The user named `b` in the settings, so each filter offers it.
        access.0.as_mut().unwrap().named.insert("b".into());
        assert!(access.shows("b") && access.shows_in(&api("Pod"), "b"));
        assert_eq!(own_places(&access, "Event"), Some(vec!["a".into(), "b".into()]));
        assert_eq!(places(&access, "Pod", &["b"]), None);
        // Without a namespace of its own the user would see nothing.
        let access = load(&client, &["b", "c"]);
        assert!(access.shows("b") && access.shows("c"));
        assert_eq!(places(&access, "Event", &[]), Some(Vec::new()));
    }

    #[test]
    fn the_services_of_the_whole_cluster_open_no_namespace() {
        // As on EKS: the rules are not complete, the services are everywhere, and the pods and the deployments only in `a`.
        let load = |wide: &'static str| {
            let rules = move |namespace: &str| if namespace == "a" { told(&[rule(&[wide, "pods", "deployments"], &["list"])], true) } else { told(&[rule(&[wide], &["list"])], true) };
            let (client, _) = server(rules, move |_, resource, namespace| Some(resource == wide || namespace == "a" && ["pods", "deployments"].contains(&resource)));
            load_all(&client, &["a".into(), "b".into()], &all_kinds())
        };
        for wide in ["services", "configmaps", "secrets"] {
            let access = load(wide);
            assert!(access.shows("a") && !access.shows("b"), "{wide}");
            assert_eq!(places(&access, "Pod", &[]), Some(vec!["a".into()]));
            assert_eq!(places(&access, "Service", &[]), (wide == "services").then(Vec::new));
        }
        for wide in ["pods", "deployments"] {
            assert!(load(wide).shows("b"), "{wide}");
        }
    }

    #[test]
    fn a_page_with_many_kinds_stays_in_the_namespaces_of_the_user() {
        // The role allows all kinds but the main ones in the whole cluster, for example the jobs and the cron jobs. The pods are only in `a`.
        let is_main = |resource: &str| MAIN.iter().any(|(_, plural)| *plural == resource);
        for incomplete in [false, true] {
            let others: Vec<_> = KINDS.iter().map(|k| &*k.api.plural).filter(|plural| !is_main(plural)).collect();
            let others = rule(&others, &["list"]);
            let rules = move |namespace: &str| if namespace == "a" { told(&[others.clone(), rule(&["pods"], &["list"])], incomplete) } else { told(std::slice::from_ref(&others), incomplete) };
            let (client, _) = server(rules, move |_, resource, namespace| Some(resource != "*" && if is_main(resource) { (resource, namespace) == ("pods", "a") } else { true }));
            let access = load_all(&client, &["a".into(), "b".into()], &all_kinds());
            assert!(access.shows("a") && !access.shows("b"));
            for kind in KINDS.iter().filter(|k| k.namespaced) {
                let wanted = (kind.api.plural == "pods" || !is_main(&kind.api.plural)).then(|| vec!["a".to_owned()]);
                assert_eq!(access.narrow_own(&kind.api, &[]), wanted, "{}", kind.api.kind);
            }
        }
    }

    #[test]
    fn many_namespaces_do_not_hide_the_ones_of_the_user() {
        // A webhook tells no rules. There are more questions than Rens may ask.
        let names = many(150);
        let (client, _) = server(|_| told(&[], true), |_, resource, namespace| Some(matches!((resource, namespace), ("pods", "n7") | ("secrets", "n149"))));
        let access = load_all(&client, &names, &all_kinds());
        assert_eq!(names.iter().filter(|n| access.shows(n)).collect::<Vec<_>>(), ["n7", "n149"]);
        // No list asks a namespace that is hidden.
        assert!(KINDS.iter().filter(|k| k.namespaced).all(|k| access.narrow(&k.api, &[]).is_none_or(|names| !names.is_empty() && names.iter().all(|n| access.shows(n)))));
    }

    #[test]
    fn the_last_of_many_namespaces_stays() {
        // The main kinds alone need more than 1000 questions.
        let names = many(300);
        let (client, _) = server(|_| told(&[], true), |_, resource, namespace| Some((resource, namespace) == ("secrets", "n299")));
        let access = load_all(&client, &names, &all_kinds());
        assert_eq!(names.iter().filter(|n| access.shows(n)).collect::<Vec<_>>(), ["n299"]);
        assert_eq!(places(&access, "Secret", &[]), Some(vec!["n299".into()]));
    }

    #[test]
    fn a_namespace_without_an_answer_about_the_main_kinds_stays() {
        // In `b` the server tells only about the events.
        let (client, _) = server(|_| told(&[], true), |_, resource, namespace| (namespace != "b" || resource == "events").then_some((resource, namespace) == ("pods", "a")));
        let access = load(&client, &["a", "b"]);
        assert!(access.shows("a") && access.shows("b"));
    }

    #[test]
    fn a_server_that_cannot_tell_hides_nothing() {
        let (client, _) = server(|_| told(&[], true), |_, resource, _| (resource == "*").then_some(false));
        let access = load(&client, &["a"]);
        assert!(access.may_list(&api("Node")) && access.may_list(&api("Secret")) && access.shows("a"));
        assert_eq!(own_places(&access, "Pod"), Some(vec!["a".into()]));
    }

    #[test]
    fn a_namespace_is_hidden_while_the_server_does_not_answer() {
        let (client, _) = server(|_| told(&[], true), |_, _, _| Some(false));
        let client = slow(client, |resource, _| resource != "*");
        let mut check = start(&client, &["a".into()], &some_kinds()).unwrap();
        assert!(RUNTIME.block_on(async { tokio::time::timeout(Duration::from_millis(300), check.run(None, None)).await }).is_err());
        let access = check.access();
        assert_eq!(access.checking(), Some((0, 1)));
        assert!(!access.shows("a") && access.may_list(&api("Node")));
        // Never an empty list here, because that is the whole cluster.
        assert_eq!(places(&access, "Pod", &[]), None);
    }

    #[test]
    fn a_thousand_namespaces_show_as_the_answers_come() {
        // As on EKS: the rules know three namespaces, and only a webhook knows `n900`. The services are everywhere.
        let names = many(1000);
        let rules = |namespace: &str| if ["n3", "n500", "n999"].contains(&namespace) { told(&[rule(&["services", "pods"], &["list"])], true) } else { told(&[rule(&["services"], &["list"])], true) };
        let (client, _) = server(rules, |_, resource, namespace| Some(resource == "services" || (resource, namespace) == ("pods", "n900")));
        let (hangs, order) = (Arc::new(AtomicBool::new(true)), Arc::new(Mutex::new(Vec::new())));
        let client = slow(client, {
            let (hangs, order) = (hangs.clone(), order.clone());
            move |resource, namespace| {
                if !namespace.is_empty() {
                    order.lock().unwrap().push(resource.to_owned());
                }
                !namespace.is_empty() && hangs.load(Ordering::Relaxed)
            }
        });
        let mut check = start(&client, &names, &all_kinds()).unwrap();
        let shown = |access: &Access| names.iter().filter(|n| access.shows(n)).cloned().collect::<Vec<_>>();
        // The single questions get no answer yet, but the rules are enough for the namespaces that they know.
        RUNTIME.block_on(async {
            for _ in 0..100 {
                if tokio::time::timeout(Duration::from_millis(300), check.run(None, None)).await.is_err() && check.told.iter().all(Option::is_some) {
                    return;
                }
            }
            panic!("the rules take too long");
        });
        let access = check.access();
        assert_eq!(shown(&access), ["n3", "n500", "n999"]);
        assert_eq!(places(&access, "Pod", &[]), Some(vec!["n3".into(), "n500".into(), "n999".into()]));
        assert_eq!(places(&access, "Service", &[]), Some(Vec::new()));
        assert_eq!(access.checking(), Some((0, 1000)));

        hangs.store(false, Ordering::Relaxed);
        order.lock().unwrap().clear();
        let jobs = api("Job");
        RUNTIME.block_on(check.run(Some(&jobs), None)).unwrap();
        // The kind on the screen came first, in all namespaces.
        let order = order.lock().unwrap().clone();
        assert_eq!(order.iter().position(|resource| resource != "jobs"), Some(1000));

        // At the end the namespace of the webhook is there too, and nothing was hidden or opened by mistake.
        let access = check.access();
        assert_eq!((access.checking(), check.is_needed(None)), (None, false));
        assert_eq!(shown(&access), ["n3", "n500", "n900", "n999"]);
        assert_eq!(places(&access, "Pod", &["n900", "n901"]), Some(vec!["n900".into()]));
    }

    #[test]
    fn a_kind_is_refused_only_when_no_answer_can_change_it() {
        let (client, _) = server(|_| told(&[], true), |_, _, _| Some(false));
        let hangs = Arc::new(AtomicBool::new(true));
        let client = slow(client, {
            let hangs = hangs.clone();
            move |_, namespace| !namespace.is_empty() && hangs.load(Ordering::Relaxed)
        });
        let mut check = start(&client, &["a".into()], &some_kinds()).unwrap();
        assert!(RUNTIME.block_on(async { tokio::time::timeout(Duration::from_millis(300), check.run(None, None)).await }).is_err());
        let refused = |check: &Check| ["Node", "Pod"].map(|kind| check.access().is_refused(&api(kind)));
        assert!(!check.access().may_list(&api("Pod")));
        assert_eq!(refused(&check), [true, false]);
        hangs.store(false, Ordering::Relaxed);
        RUNTIME.block_on(check.run(None, None)).unwrap();
        assert_eq!(refused(&check), [true, true]);
        // Nobody asked about the rights, so only the server can refuse.
        assert!(!Access::default().is_refused(&api("Node")));
    }

    #[test]
    fn a_lost_connection_opens_nothing() {
        let (client, _) = server(|_| told(&[], true), |_, resource, namespace| Some((resource, namespace) == ("pods", "n70")));
        // The connection breaks after 200 requests.
        let (is_lost, count) = (Arc::new(AtomicBool::new(true)), Arc::new(AtomicUsize::new(0)));
        let service = tower::service_fn({
            let is_lost = is_lost.clone();
            move |request: http::Request<kube::client::Body>| {
                let fails = count.fetch_add(1, Ordering::Relaxed) > 200 && is_lost.load(Ordering::Relaxed);
                let client = client.clone();
                async move { if fails { Err(kube::Error::Service("reset".into())) } else { client.send(request).await } }
            }
        });
        let client = {
            let _context = RUNTIME.enter();
            Client::new(service, "default")
        };
        let mut check = start(&client, &many(100), &all_kinds()).unwrap();
        assert!(!RUNTIME.block_on(check.run(None, None)).unwrap());
        let access = check.access();
        assert!(access.checking().is_some_and(|(checked, all)| checked < all));
        assert!(many(100).iter().all(|name| !access.shows(name)));
        // The same questions get their answers when the connection is back.
        is_lost.store(false, Ordering::Relaxed);
        assert!(RUNTIME.block_on(check.run(None, None)).unwrap());
        let access = check.access();
        assert_eq!((access.checking(), many(100).into_iter().filter(|name| access.shows(name)).collect::<Vec<_>>()), (None, vec!["n70".to_owned()]));
    }

    #[test]
    fn all_namespaces_do_not_show_before_the_end() {
        // The role has only the services, so at the end they open all namespaces.
        let (client, _) = server(|_| told(&[rule(&["services"], &["list"])], true), |_, resource, _| Some(resource == "services"));
        let mut check = start(&client, &many(3), &all_kinds()).unwrap();
        let mut steps = 0;
        while check.is_needed(None) {
            // The time is always over, as on a slow computer, and each step still gets an answer.
            assert!(steps < 1000, "the check does not go on");
            let access = check.access();
            assert!(!access.shows("n1") && access.checking().is_some());
            RUNTIME.block_on(check.run(None, Some(Instant::now()))).unwrap();
            steps += 1;
        }
        assert!(steps > 1 && check.access().shows("n1"));
    }
}
