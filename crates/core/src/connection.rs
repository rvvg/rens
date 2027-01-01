//! The connection to a cluster. It can break and come back, and those who use its client do not have to know that.

use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, PoisonError, Weak};
use std::task::{Context, Poll};
use std::time::Duration;

use futures::FutureExt;
use futures::future::BoxFuture;
use http::{Method, Request, Response, Uri, header};
use kube::client::Body;
use kube::client::AuthError;
use kube::config::{AuthInfo, KubeConfigOptions};
pub use kube::config::Kubeconfig;
use kube::{Client, Config};
use tokio::net::TcpStream;
use tokio::sync::Mutex;
use tokio::sync::watch::Sender;
use tracing::{Instrument, Span, debug, info, info_span, warn};

use crate::shell_env::Env;
use crate::state::ClusterSettings;
use crate::error::login_error;
use crate::{Error, Result, kubeconfig};

/// How long the API server can take to say its version. It answers this from memory.
/// A slow network must not look like a lost one, because that ends all requests.
const ANSWER: Duration = Duration::from_secs(10);
const CONNECT: Duration = Duration::from_secs(10);
/// A program that gets the credentials can wait for the user in a browser.
const LOGIN: Duration = Duration::from_secs(120);

/// The client of now, and how many times it changed. There is no client while the connection is broken.
struct State {
    client: Option<Client>,
    number: u64,
    /// The file that the client was made of.
    file: Arc<Kubeconfig>,
    server: Uri,
}

struct Made {
    client: Client,
    file: Arc<Kubeconfig>,
    server: Uri,
    namespace: String,
}

struct Recipe {
    path: PathBuf,
    context: String,
    settings: ClusterSettings,
    env: Env,
}

/// Held while a program gets the credentials. Nobody can stop it, so the next try waits for its end.
/// All clusters with the same program and the same arguments share it. The second one then finds the answer in the cache of the program,
/// and the user does not get one page of the browser for each cluster.
fn login(user: Option<&AuthInfo>) -> Arc<Mutex<()>> {
    static ALL: std::sync::Mutex<Vec<(String, Weak<Mutex<()>>)>> = std::sync::Mutex::new(Vec::new());
    let Some(exec) = user.and_then(|user| user.exec.as_ref()) else { return Arc::default() };
    let key = format!("{:?} {:?} {:?}", exec.command, exec.args, exec.env);
    let mut all = ALL.lock().unwrap_or_else(PoisonError::into_inner);
    all.retain(|(_, login)| login.strong_count() > 0);
    if let Some(login) = all.iter().find(|(own, _)| *own == key).and_then(|(_, login)| login.upgrade()) {
        return login;
    }
    let login = Arc::default();
    all.push((key, Arc::downgrade(&login)));
    login
}

#[derive(Clone)]
pub struct Connection {
    state: Arc<Sender<State>>,
    recipe: Arc<Recipe>,
    /// Each message of this cluster names it.
    pub(crate) span: Span,
    pub namespace: String,
}

impl Connection {
    /// `progress` gets short texts for the connection screen.
    pub async fn open(path: &Path, context: &str, settings: &ClusterSettings, env: &Env, progress: impl Fn(&str)) -> Result<Self> {
        let recipe = Recipe { path: path.to_owned(), context: context.to_owned(), settings: settings.clone(), env: env.clone() };
        let span = info_span!("cluster", cluster_id = kubeconfig::id(path, context));
        let made = new_client(&recipe, None, progress).instrument(span.clone()).await;
        let Made { client, file, server, namespace } = made.inspect_err(|error| warn!(parent: &span, %error, "cannot connect"))?;
        info!(parent: &span, "connected");
        let state = Arc::new(Sender::new(State { client: Some(client), number: 0, file, server }));
        Ok(Self { state, recipe: Arc::new(recipe), span, namespace })
    }

    /// A client for all of the app. While the connection is broken, its reads wait and its changes fail at once.
    pub fn client(&self) -> Client {
        let (state, span) = (self.state.clone(), self.span.clone());
        let send = move |request: Request<Body>| {
            // The query and the body can hold private text.
            let (state, method, path) = (state.clone(), request.method().clone(), request.uri().path().to_owned());
            let cluster = span.clone();
            async move {
                // The span of a watcher says more, and it is in the one of the cluster.
                let span = Some(Span::current()).filter(|span| !span.is_none()).unwrap_or(cluster);
                let answer = send(state, request).instrument(span.clone()).await;
                match &answer {
                    Ok(answer) if answer.status().is_client_error() || answer.status().is_server_error() => warn!(parent: &span, %method, path, status = answer.status().as_u16(), "the API server refused a request"),
                    Ok(answer) => debug!(parent: &span, %method, path, status = answer.status().as_u16(), "request"),
                    Err(error) => warn!(parent: &span, %method, path, error = without_login(error), "a request failed"),
                }
                answer
            }
        };
        Client::new(tower::service_fn(send), self.namespace.clone())
    }

    /// The kubeconfig that the client was made of. The programs must use the same one, or they can change another cluster.
    pub fn kubeconfig(&self) -> Arc<Kubeconfig> {
        self.state.borrow().file.clone()
    }

    /// A variable of the login shell.
    pub(crate) fn variable(&self, name: &str) -> Option<&str> {
        self.recipe.env.get(name).map(String::as_str)
    }

    /// Ends when the connection of now is lost. A stream that has left the HTTP client, such as a port-forward, does not know it.
    pub fn lost(&self) -> impl Future<Output = ()> + Send + use<> {
        let mut changes = self.state.subscribe();
        let number = changes.borrow().number;
        async move { _ = changes.wait_for(|s| s.number != number).await }
    }

    /// Another number means that the connection was lost since then.
    pub(crate) fn number(&self) -> u64 {
        self.state.borrow().number
    }

    /// Whether the API server answers and accepts the user. Another answer that says no is an answer too.
    pub async fn check(&self) -> Result<()> {
        let client = self.state.borrow().client.clone();
        answers(&client.ok_or_else(|| Error::Kube("there is no connection".into()))?).await
    }

    /// Ends all streams, also those that are dead and do not know it.
    pub fn close(&self) {
        warn!(parent: &self.span, "the connection is lost");
        self.state.send_modify(|state| (state.client, state.number) = (None, state.number + 1));
    }

    /// Connects again with the kubeconfig of now. Then the reads go on.
    /// With another address in the file this is an error, because what is open on the screen would change another cluster.
    pub async fn restore(&self) -> Result<()> {
        let server = self.state.borrow().server.clone();
        let login = tokio::time::timeout(LOGIN, new_client(&self.recipe, Some(&server), |_| ()).instrument(self.span.clone())).await;
        let Made { client, file, server, .. } = login.map_err(|_| Error::Login(format!("the credentials did not come in {} s", LOGIN.as_secs())))??;
        answers(&client).await?;
        self.state.send_modify(|state| *state = State { client: Some(client), number: state.number + 1, file, server });
        info!(parent: &self.span, "connected again");
        Ok(())
    }
}

/// The text for the log. The error of a login program has all that the program printed, and that can be a token.
fn without_login(error: &kube::Error) -> String {
    if login_error(error).is_some() { "cannot get the credentials".into() } else { error.to_string() }
}

/// The error of kube does not name the program.
fn not_started(program: &str, cause: &std::io::Error) -> Error {
    let place = if program.contains(std::path::MAIN_SEPARATOR) { "" } else { ". Rens looks for it in the PATH of the login shell" };
    Error::Login(format!("cannot start {program}, which gets the credentials: {cause}{place}"))
}

async fn answers(client: &Client) -> Result<()> {
    match tokio::time::timeout(ANSWER, client.apiserver_version()).await {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(kube::Error::Api(status))) if status.code != 401 => Ok(()),
        Ok(Err(error)) => Err(error.into()),
        Err(_) => Err(Error::Kube(format!("the API server did not answer in {} s", ANSWER.as_secs()))),
    }
}

/// `known` is the address that the cluster must have.
async fn new_client(recipe: &Recipe, known: Option<&Uri>, progress: impl Fn(&str)) -> Result<Made> {
    progress("Reading kubeconfig ...");
    let mut file = kubeconfig::read(&recipe.path)?;
    let original = Arc::new(file.clone());
    let user = file.contexts.iter().find(|c| c.name == recipe.context).and_then(|c| c.context.as_ref()?.user.clone());
    let user = file.auth_infos.iter().find(|a| Some(&a.name) == user.as_ref()).and_then(|a| a.auth_info.as_ref());
    let program = user.and_then(|user| user.exec.as_ref()?.command.clone()).unwrap_or_default();
    let login = login(user);
    kubeconfig::prepare(&mut file, &recipe.env);
    let options = KubeConfigOptions { context: Some(recipe.context.clone()), ..Default::default() };
    let mut config = Config::from_custom_kubeconfig(file, &options).await.map_err(|e| Error::Kubeconfig(e.to_string()))?;
    let server = config.cluster_url.clone();
    if let Some(known) = known.filter(|known| **known != server) {
        return Err(Error::Moved(format!("the kubeconfig has the address {server} for this cluster now, and it was {known}")));
    }
    config.connect_timeout = Some(CONNECT);
    // The cluster writes this name into the managed fields of what the user changes.
    if let (Ok(name), Ok(value)) = ("user-agent".parse(), "rens".parse()) {
        config.headers.push((name, value));
    }
    let proxy = recipe.settings.preferences.https_proxy.trim();
    if !proxy.is_empty() {
        config.proxy_url = Some(proxy.parse().map_err(|e| Error::Invalid(format!("the HTTPS proxy {proxy} is not a URL: {e}")))?);
    }
    let namespace = config.default_namespace.clone();

    // Without a network the programs that get the credentials would start again and again for nothing.
    if config.proxy_url.is_none() && let Some(host) = config.cluster_url.host() {
        let port = config.cluster_url.port_u16().unwrap_or(if config.cluster_url.scheme_str() == Some("http") { 80 } else { 443 });
        let connected = tokio::time::timeout(CONNECT, TcpStream::connect((host.trim_matches(['[', ']']), port))).await;
        connected.map_err(|_| Error::Kube(format!("{host}:{port} did not answer in {} s", CONNECT.as_secs())))?.map_err(|e| Error::Kube(format!("cannot connect to {host}:{port}: {e}")))?;
    }

    progress("Getting credentials ...");
    // A credential plugin is a program, and kube waits for it on the calling thread.
    let login = login.lock_owned().await;
    let work = move || {
        let _login = login;
        Client::try_from(config)
    };
    let client = tokio::task::spawn_blocking(work).await.map_err(|e| Error::Kube(format!("the connection stopped: {e}")))?;
    let client = client.map_err(|error| match error {
        kube::Error::Auth(AuthError::AuthExecStart(cause)) => not_started(&program, &cause),
        error => error.into(),
    })?;
    Ok(Made { client, file: original, server, namespace })
}

/// Sends a request through the client of now. A read starts again when the connection breaks before the answer.
async fn send(state: Arc<Sender<State>>, request: Request<Body>) -> kube::Result<Response<Cut>> {
    let lost = |text: &str| kube::Error::Service(text.into());
    let is_read = request.method() == Method::GET && !request.headers().contains_key(header::UPGRADE);
    let (parts, body) = request.into_parts();
    let mut body = Some(body);
    let mut changes = state.subscribe();
    loop {
        if is_read {
            // The sender lives as long as `state`, so this cannot fail.
            _ = changes.wait_for(|s| s.client.is_some()).await;
        }
        let (client, number) = {
            let now = state.borrow();
            (now.client.clone(), now.number)
        };
        let Some(client) = client else {
            if is_read {
                continue;
            }
            return Err(lost("there is no connection to the cluster now"));
        };
        let mut watched = state.subscribe();
        let mut end = async move { _ = watched.wait_for(|s| s.number != number).await }.boxed();
        let request = Request::from_parts(parts.clone(), body.take().unwrap_or_else(Body::empty));
        tokio::select! {
            response = client.send(request) => return response.map(|r| r.map(|body| Cut { body: Some(body), end })),
            () = &mut end => {
                if !is_read {
                    return Err(lost("the connection to the cluster was lost. It is not known whether the change was made"));
                }
            }
        }
    }
}

/// A body that fails when the connection breaks, so that nobody takes a part for the whole. A watcher then asks for the changes after the last one that it has.
struct Cut {
    body: Option<Body>,
    end: BoxFuture<'static, ()>,
}

impl http_body::Body for Cut {
    type Data = <Body as http_body::Body>::Data;
    type Error = <Body as http_body::Body>::Error;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<kube::Result<http_body::Frame<Self::Data>>>> {
        let this = &mut *self;
        let Some(body) = &mut this.body else { return Poll::Ready(None) };
        if this.end.poll_unpin(cx).is_ready() {
            this.body = None;
            return Poll::Ready(Some(Err(kube::Error::Service("the connection to the cluster was lost".into()))));
        }
        Pin::new(body).poll_frame(cx)
    }
}

#[cfg(test)]
pub mod tests {
    use futures::AsyncBufReadExt;
    use futures::StreamExt;
    use futures::stream::BoxStream;

    use super::*;
    use crate::cluster::RUNTIME;

    pub fn connection(client: Client) -> Connection {
        connection_with(client, Env::new())
    }

    pub fn connection_with(client: Client, env: Env) -> Connection {
        let recipe = Recipe { path: PathBuf::new(), context: String::new(), settings: ClusterSettings::default(), env };
        Connection { state: Arc::new(Sender::new(State { client: Some(client), number: 0, file: Arc::default(), server: Uri::default() })), recipe: Arc::new(recipe), span: Span::none(), namespace: String::new() }
    }

    /// The parts of an answer, which come one after another.
    struct Parts(BoxStream<'static, kube::Result<String>>);

    impl http_body::Body for Parts {
        type Data = <Body as http_body::Body>::Data;
        type Error = kube::Error;
        fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<kube::Result<http_body::Frame<Self::Data>>>> {
            self.0.poll_next_unpin(cx).map(|part| part.map(|text| text.map(|text| http_body::Frame::data(text.into_bytes().into()))))
        }
    }

    /// A server that gives `answer` for the path and the query of a request.
    pub fn server(answer: impl Fn(&str) -> BoxStream<'static, kube::Result<String>> + Send + 'static) -> Client {
        server_with_status(move |url| (200, answer(url)))
    }

    /// The same, with the HTTP status of each answer.
    pub fn server_with_status(answer: impl Fn(&str) -> (u16, BoxStream<'static, kube::Result<String>>) + Send + 'static) -> Client {
        let _context = RUNTIME.enter();
        Client::new(
            tower::service_fn(move |request: Request<Body>| {
                let (status, parts) = answer(&request.uri().to_string());
                async move { Ok::<_, kube::Error>(Response::builder().status(status).body(Parts(parts)).unwrap()) }
            }),
            "",
        )
    }

    fn silent() -> Client {
        Client::new(tower::service_fn(|_: Request<Body>| std::future::pending::<kube::Result<Response<Body>>>()), "")
    }

    fn talking(text: &'static str) -> Client {
        Client::new(tower::service_fn(move |_: Request<Body>| async move { Ok::<_, kube::Error>(Response::new(Body::from(text.as_bytes().to_vec()))) }), "")
    }

    fn get() -> Request<Vec<u8>> {
        Request::get("/").body(Vec::new()).unwrap()
    }

    fn replace(connection: &Connection, client: Client) {
        connection.state.send_modify(|s| (s.client, s.number) = (Some(client), s.number + 1));
    }

    #[test]
    fn the_log_has_no_output_of_a_login_program() {
        let failed = || AuthError::AuthExec("t0ken".into());
        for error in [kube::Error::Auth(failed()), kube::Error::Service(failed().into()), kube::Error::Service(kube::Error::Auth(failed()).into())] {
            assert!(error.to_string().contains("t0ken"));
            assert_eq!(without_login(&error), "cannot get the credentials");
        }
        assert!(without_login(&kube::Error::Service("closed".into())).contains("closed"));
    }

    #[test]
    fn only_a_refused_login_is_no_connection() {
        for (code, is_accepted) in [(200, true), (401, false), (403, true), (500, true)] {
            let answer = serde_json::json!({"kind": "Status", "apiVersion": "v1", "status": "Failure", "message": "no", "reason": "No", "code": code,
                "major": "1", "minor": "35", "gitVersion": "v1.35.0", "gitCommit": "", "gitTreeState": "", "buildDate": "", "goVersion": "", "compiler": "", "platform": ""});
            let client = server_with_status(move |_| (code, futures::stream::iter([Ok(answer.to_string())]).boxed()));
            match RUNTIME.block_on(connection(client).check()) {
                Ok(()) => assert!(is_accepted, "{code}"),
                Err(Error::Login(text)) => assert!(!is_accepted && text == "The API server answered 401: no", "{code} {text}"),
                Err(error) => panic!("{code} {error}"),
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_error_of_a_login_program_is_readable() {
        use std::os::unix::process::ExitStatusExt as _;
        let failed = || AuthError::AuthExecRun { cmd: "gcp".into(), out: std::process::Output { status: std::process::ExitStatus::from_raw(256), stdout: Vec::new(), stderr: b"log in again\n".to_vec() }.into() };
        // A program that runs later, to renew the token, gives the second one.
        for error in [kube::Error::Auth(failed()), kube::Error::Service(failed().into())] {
            let error = Error::from(error);
            assert!(matches!(&error, Error::Login(text) if text.starts_with("gcp could not get credentials") && text.ends_with(": log in again")), "{error}");
        }
    }

    #[test]
    fn a_login_program_that_does_not_start_is_named() {
        let dir = crate::files::tests::TempDir::new("login-program");
        // The port must answer, because the program starts only after that.
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = server.local_addr().unwrap();
        let missing = dir.0.join("no-such-plugin").display().to_string();
        for (program, has_place) in [(missing.as_str(), false), ("no-such-rens-plugin", true)] {
            let path = dir.0.join("config");
            let config = serde_json::json!({
                "clusters": [{"name": "c", "cluster": {"server": format!("http://{address}")}}],
                "contexts": [{"name": "one", "context": {"cluster": "c", "user": "u"}}],
                "users": [{"name": "u", "user": {"exec": {"command": program, "args": ["t0ken"]}}}],
            });
            std::fs::write(&path, config.to_string()).unwrap();
            let made = RUNTIME.block_on(Connection::open(&path, "one", &ClusterSettings::default(), &Env::new(), |_| ()));
            let error = made.err().unwrap();
            assert!(matches!(error, Error::Login(_)));
            let error = error.to_string();
            assert!(error.contains(program) && !error.contains("t0ken"), "{error}");
            assert_eq!(error.contains("PATH of the login shell"), has_place, "{error}");
        }
    }

    #[test]
    fn clusters_with_one_program_log_in_one_after_another() {
        let user = |command: &str, args: &str| -> AuthInfo { serde_json::from_value(serde_json::json!({"exec": {"command": command, "args": [args]}})).unwrap() };
        let (first, same, other) = (login(Some(&user("oidc", "a"))), login(Some(&user("oidc", "a"))), login(Some(&user("oidc", "b"))));
        assert!(Arc::ptr_eq(&first, &same) && !Arc::ptr_eq(&first, &other));
        // Users without a program do not wait for each other.
        assert!(!Arc::ptr_eq(&login(None), &login(Some(&AuthInfo::default()))));
    }

    #[test]
    fn a_read_goes_on_with_the_new_connection() {
        RUNTIME.block_on(async {
            let connection = connection(silent());
            let client = connection.client();
            let read = tokio::spawn(async move { client.request_text(get()).await });
            tokio::time::sleep(Duration::from_millis(50)).await;
            connection.close();
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert!(!read.is_finished());
            replace(&connection, talking("hello"));
            assert_eq!(read.await.unwrap().unwrap(), "hello");
        });
    }

    #[test]
    fn a_change_is_not_sent_later() {
        RUNTIME.block_on(async {
            let connection = connection(silent());
            let client = connection.client();
            let post = || Request::post("/").body(Vec::new()).unwrap();
            let sent = tokio::spawn({
                let client = client.clone();
                async move { client.request_text(post()).await }
            });
            tokio::time::sleep(Duration::from_millis(50)).await;
            connection.close();
            assert!(sent.await.unwrap().unwrap_err().to_string().contains("not known"));
            assert!(client.request_text(post()).await.unwrap_err().to_string().contains("no connection"));
            replace(&connection, talking("done"));
            assert_eq!(client.request_text(post()).await.unwrap(), "done");
        });
    }

    #[test]
    fn a_dead_stream_ends() {
        struct Dead;
        impl http_body::Body for Dead {
            type Data = <Body as http_body::Body>::Data;
            type Error = kube::Error;
            fn poll_frame(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<kube::Result<http_body::Frame<Self::Data>>>> {
                Poll::Pending
            }
        }
        RUNTIME.block_on(async {
            let connection = connection(Client::new(tower::service_fn(|_: Request<Body>| async { Ok::<_, kube::Error>(Response::new(Dead)) }), ""));
            let mut lines = Box::pin(connection.client().request_stream(get()).await.unwrap().lines());
            assert!(tokio::time::timeout(Duration::from_millis(50), lines.next()).await.is_err());
            connection.close();
            assert!(tokio::time::timeout(Duration::from_secs(5), lines.next()).await.unwrap().unwrap().is_err());
        });
    }
}
