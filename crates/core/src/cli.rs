//! `kubectl` for the terminals, `apply` and port forwards. It gets a kubeconfig of its own with one context.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use kube::config::Kubeconfig;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::task::JoinHandle;
use tracing::warn;

use crate::json::Json;
use crate::programs::Loaded;
use crate::cluster::RUNTIME;
use crate::shell_env::Env;
use crate::state::{self, ClusterSettings, Preferences};
use crate::{Error, Result, files};

/// A running program that is found with the environment of the login shell. Its kubeconfig is deleted when this is dropped.
pub struct Cli {
    pub kubeconfig: PathBuf,
    pub kubectl: PathBuf,
    pub helm: Option<PathBuf>,
    /// Where an object goes that needs a namespace and does not name one.
    pub namespace: String,
    /// What each program gets: the environment of the login shell and `KUBECONFIG`.
    pub env: Env,
    /// Helm loads charts from the internet, so it has the proxy of the app too.
    pub helm_env: Env,
}

/// All that Rens runs kubectl for. It reads the cluster through the `kube` library, so there is no `get`, `describe` or `logs`.
const VERBS: [&str; 5] = ["attach", "debug", "drain", "exec", "port-forward"];

pub fn is_allowed(args: &[impl AsRef<str>]) -> bool {
    args.first().is_some_and(|verb| VERBS.contains(&verb.as_ref()))
}

/// Where each `Cli` has its folder. The temporary folder of macOS and of Windows belongs to the user, and the one of Linux to all users.
fn folder() -> PathBuf {
    if cfg!(all(target_os = "linux", not(test))) { state::own_folder().join("run") } else { std::env::temp_dir() }
}

/// Makes a folder that only the user can open. One that exists already is not ours, so the next number is tried.
fn new_folder(parent: &Path) -> Result<PathBuf> {
    static NUMBER: AtomicU32 = AtomicU32::new(0);
    std::fs::create_dir_all(parent)?;
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    loop {
        let folder = parent.join(format!("rens-{}-{}", std::process::id(), NUMBER.fetch_add(1, Ordering::Relaxed)));
        match builder.create(&folder) {
            Ok(()) => return Ok(folder),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(Error::Command(format!("cannot make the folder {}: {e}", folder.display()))),
        }
    }
}

/// Deletes the folders that a crash left. Other systems clean their temporary folder themselves.
#[cfg(target_os = "linux")]
pub fn clean() {
    delete_old(&folder(), |pid| !Path::new("/proc").join(pid).exists());
}

#[cfg(any(target_os = "linux", test))]
fn delete_old(parent: &Path, is_gone: impl Fn(&str) -> bool) {
    // Without the folder there is nothing to delete.
    for entry in std::fs::read_dir(parent).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let pid = name.strip_prefix("rens-").and_then(|n| n.split_once('-')).map(|(pid, _)| pid).filter(|pid| pid.parse::<u32>().is_ok());
        if pid.is_some_and(&is_gone)
            && let Err(error) = std::fs::remove_dir_all(entry.path())
        {
            warn!(path = %entry.path().display(), %error, "cannot delete the folder");
        }
    }
}

/// The first path that is set, or the program of this name in the `PATH` of `env`.
fn program(own: &[&String], name: &str, env: &Env) -> Option<PathBuf> {
    own.iter().find(|p| !p.trim().is_empty()).map(|p| files::expand(p.trim())).or_else(|| find(name, env))
}

impl Cli {
    /// `config` is the content of the file at `path`. Blocks on files.
    pub fn new(config: &Kubeconfig, path: &Path, context: &str, settings: &ClusterSettings, preferences: &Preferences, env: &Env, loaded: &Loaded) -> Result<Self> {
        let kubectl = program(&[&settings.preferences.kubectl_path, &loaded.kubectl, &preferences.kubectl_binaries_path], "kubectl", env);
        let kubectl = kubectl.ok_or_else(|| Error::Command("Rens has no kubectl. It is not in the PATH of the login shell, and it was not downloaded. Set its path in the settings.".into()))?;
        let helm = program(&[&settings.preferences.helm_path, &preferences.helm_binaries_path, &loaded.helm], "helm", env);
        let mut config = isolated(config.clone(), path, context, settings.preferences.https_proxy.trim())?;
        let namespace = settings.preferences.default_namespace.trim();
        if let Some(context) = config.contexts.first_mut().and_then(|c| c.context.as_mut()).filter(|_| !namespace.is_empty()) {
            context.namespace = Some(namespace.to_owned());
        }
        let mut helm_env = env.clone();
        // As in Freelens, the proxy of the shell is stronger. The cluster itself has its own proxy setting.
        if !["HTTPS_PROXY", "https_proxy"].iter().any(|name| env.contains_key(*name)) {
            let server = config.clusters.first().and_then(|c| c.cluster.as_ref()?.server.as_ref()?.parse::<http::Uri>().ok());
            crate::http::set_proxy(&mut helm_env, &preferences.https_proxy, server.as_ref().and_then(|s| s.host()));
        }
        Self::with(&config, kubectl, helm, env.clone(), helm_env)
    }

    /// For the commands of Helm that need no cluster. Blocks on files.
    pub fn without_cluster(preferences: &Preferences, env: &Env, loaded: &Loaded) -> Result<Self> {
        let helm = program(&[&preferences.helm_binaries_path, &loaded.helm], "helm", env);
        let mut helm_env = env.clone();
        crate::http::set_proxy(&mut helm_env, &preferences.https_proxy, None);
        Self::with(&Kubeconfig::default(), PathBuf::from("kubectl"), helm, env.clone(), helm_env)
    }

    fn with(config: &Kubeconfig, kubectl: PathBuf, helm: Option<PathBuf>, mut env: Env, mut helm_env: Env) -> Result<Self> {
        let text = serde_json::to_vec(config).map_err(|e| Error::Kubeconfig(e.to_string()))?;
        let kubeconfig = new_folder(&folder())?.join("kubeconfig");
        files::write_private(&kubeconfig, &text)?;
        for env in [&mut env, &mut helm_env] {
            env.insert("KUBECONFIG".into(), kubeconfig.display().to_string());
        }
        let namespace = config.contexts.first().and_then(|c| c.context.as_ref()?.namespace.clone()).unwrap_or_else(|| "default".into());
        Ok(Self { kubeconfig, kubectl, helm, namespace, env, helm_env })
    }

    fn command(&self, args: &[&str]) -> Command {
        debug_assert!(is_allowed(args), "see VERBS: kubectl {args:?}");
        let mut command = Command::new(&self.kubectl);
        command.args(args).env_clear().envs(&self.env).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
        command
    }

    /// The folders of the programs that the `PATH` of the user does not lead to.
    fn folders(&self) -> Vec<String> {
        let programs = [("kubectl", Some(&self.kubectl)), ("helm", self.helm.as_ref())];
        let hidden = programs.into_iter().filter_map(|(name, path)| path.filter(|p| p.ends_with(name) && find(name, &self.env).as_ref() != Some(p)));
        hidden.filter_map(|p| p.parent()).map(|p| quote(&p.display().to_string())).collect()
    }

    /// How to start `shell` so that it uses this cluster. Blocks on files.
    ///
    /// The start files of the user can set `KUBECONFIG` too. A terminal of one cluster would then change another one.
    /// So the value of this cluster is set after them. The same is true for `PATH`.
    pub fn shell(&self, shell: &str) -> Result<(Vec<String>, Env)> {
        if cfg!(windows) {
            let mut env = self.env.clone();
            let dirs = [Some(&self.kubectl), self.helm.as_ref()].into_iter().flatten().filter_map(|p| p.parent()).filter(|p| !p.as_os_str().is_empty());
            let path = env.get("PATH").map(String::as_str).unwrap_or_default();
            let joined = std::env::join_paths(dirs.map(Path::to_path_buf).chain(std::env::split_paths(path)))
                .map_err(|e| Error::Command(e.to_string()))?;
            env.insert("PATH".into(), joined.to_string_lossy().into_owned());
            return Ok((Vec::new(), env));
        }
        let folder = self.kubeconfig.parent().unwrap_or(Path::new("/"));
        let (own, config) = (quote(&folder.display().to_string()), quote(&self.kubeconfig.display().to_string()));
        let mut env = self.env.clone();
        let folders = self.folders();
        let set = folders.iter().fold(format!("export KUBECONFIG={config}\n"), |set, folder| format!("{set}export PATH={folder}:\"$PATH\"\n"));
        let args = match Path::new(shell).file_name().and_then(|n| n.to_str()).unwrap_or_default() {
            "zsh" => {
                // zsh reads its files from ZDOTDIR. Each of these runs the one of the user.
                let run = |name: &str| format!("ZDOTDIR=\"$RENS_ZDOTDIR\"\n[ -r \"$ZDOTDIR/{name}\" ] && . \"$ZDOTDIR/{name}\"\nRENS_ZDOTDIR=\"$ZDOTDIR\"\n");
                let back = format!("ZDOTDIR={own}\n");
                // The global file has put the history into ZDOTDIR.
                let history = format!("[ \"$HISTFILE\" = {own}/.zsh_history ] && HISTFILE=\"$RENS_ZDOTDIR/.zsh_history\"\n");
                let last = format!("unset RENS_ZDOTDIR\n{set}");
                for (name, text) in [
                    (".zshenv", run(".zshenv") + &back),
                    (".zprofile", run(".zprofile") + &back),
                    (".zshrc", history + &run(".zshrc") + &back),
                    (".zlogin", run(".zlogin") + &last),
                ] {
                    files::write_private(&folder.join(name), text.as_bytes())?;
                }
                let dir = env.get("ZDOTDIR").or(env.get("HOME")).cloned().unwrap_or_default();
                env.insert("RENS_ZDOTDIR".into(), dir);
                env.insert("ZDOTDIR".into(), folder.display().to_string());
                vec!["--login".into()]
            }
            "bash" => {
                let file = folder.join("bashrc");
                let user = "[ -r /etc/profile ] && . /etc/profile\nfor f in ~/.bash_profile ~/.bash_login ~/.profile; do [ -r \"$f\" ] && { . \"$f\"; break; }; done\nunset f\n";
                files::write_private(&file, format!("{user}{set}").as_bytes())?;
                vec!["--init-file".into(), file.display().to_string()]
            }
            "fish" => vec!["--login".into(), "--init-command".into(), folders.iter().fold(format!("set -gx KUBECONFIG {config}"), |set, folder| format!("{set}; set -gx PATH {folder} $PATH"))],
            _ => vec!["-l".into()],
        };
        Ok((args, env))
    }

    /// Runs kubectl to its end.
    pub async fn run(&self, args: &[String]) -> Result<()> {
        let args: Vec<_> = args.iter().map(String::as_str).collect();
        let work = self.command(&args).output();
        let output = tokio::time::timeout(Duration::from_secs(60), work).await.map_err(|_| Error::Command("kubectl did not finish in 60 s".into()))?;
        let output = output.map_err(|e| self.not_started(&e))?;
        if output.status.success() { Ok(()) } else { Err(Error::Command(String::from_utf8_lossy(&output.stderr).trim().to_owned())) }
    }

    /// Adds a debug container to a pod and waits until a terminal can attach to it.
    pub async fn debug(&self, pod: &crate::actions::Target, debug: &crate::menu::Debug) -> Result<()> {
        let namespace = pod.namespace.as_deref().unwrap_or("default");
        let file = if debug.custom.is_null() {
            None
        } else {
            // In the private folder of this value, which goes away with it.
            let path = self.kubeconfig.with_file_name(format!("{}.json", debug.name));
            files::write_private(&path, debug.custom.to_string().as_bytes())?;
            Some(path.display().to_string())
        };
        self.run(&crate::menu::debug(namespace, &pod.name, debug, file.as_deref())).await?;
        for _ in 0..240 {
            let object = pod.get().await?;
            let state = debug_state(&object, &debug.name);
            if state.has("/running") {
                return Ok(());
            }
            if state.has("/terminated") {
                return Err(Error::Kube(format!("the debug container ended: {} {}", state.str("/terminated/reason"), state.str("/terminated/message"))));
            }
            if ["ErrImagePull", "InvalidImageName"].contains(&state.str("/waiting/reason")) {
                return Err(Error::Kube(format!("the image {} cannot be pulled: {}", debug.image, state.str("/waiting/message"))));
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        Err(Error::Kube("the debug container did not start in 2 minutes".into()))
    }

    /// Ends a debug container and waits until the cluster says so.
    pub async fn stop_debug(&self, pod: &crate::actions::Target, container: &str) -> Result<()> {
        self.run(&crate::menu::stop_debug(pod.namespace.as_deref().unwrap_or("default"), &pod.name, container)).await?;
        for _ in 0..30 {
            if !debug_state(&pod.get().await?, container).has("/running") {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        Err(Error::Kube(format!("The debug container {container} still runs. Attach to it and type `exit`.")))
    }

    fn not_started(&self, error: &std::io::Error) -> Error {
        Error::Command(format!("cannot start {}: {error}", self.kubectl.display()))
    }
}

fn debug_state<'a>(pod: &'a Value, container: &str) -> &'a Value {
    pod.list("/status/ephemeralContainerStatuses").iter().find(|s| s.str("/name") == container).map_or(&Value::Null, |s| s.at("/state"))
}

impl Drop for Cli {
    fn drop(&mut self) {
        if let Some(folder) = self.kubeconfig.parent()
            && let Err(error) = std::fs::remove_dir_all(folder)
        {
            warn!(path = %folder.display(), %error, "cannot delete the folder");
        }
    }
}

fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// Looks in the `PATH` of `env`, because the one of an app from Finder is short.
pub fn find(program: &str, env: &Env) -> Option<PathBuf> {
    let path = env.get("PATH").cloned().or_else(|| std::env::var("PATH").ok())?;
    #[cfg(windows)]
    let program = format!("{program}.exe");
    std::env::split_paths(&path).map(|folder| folder.join(Path::new(&program))).find(|p| p.is_file())
}

/// The file with one context and full paths, because a relative path starts at the folder of the original file.
fn isolated(mut config: Kubeconfig, path: &Path, context: &str, proxy: &str) -> Result<Kubeconfig> {
    config.contexts.retain(|c| c.name == context);
    let chosen = config.contexts.first().and_then(|c| c.context.as_ref());
    let chosen = chosen.ok_or_else(|| Error::Kubeconfig(format!("no context {context} in {}", path.display())))?;
    config.clusters.retain(|c| c.name == chosen.cluster);
    config.auth_infos.retain(|u| Some(&u.name) == chosen.user.as_ref());
    config.current_context = Some(context.to_owned());
    if !proxy.is_empty() {
        for cluster in config.clusters.iter_mut().filter_map(|c| c.cluster.as_mut()) {
            cluster.proxy_url = Some(proxy.to_owned());
        }
    }
    for exec in config.auth_infos.iter_mut().filter_map(|u| u.auth_info.as_mut()?.exec.as_mut()) {
        // A command without a slash comes from PATH.
        if let (Some(command), Some(folder)) = (&mut exec.command, path.parent())
            && command.contains('/')
        {
            *command = folder.join(&*command).display().to_string();
        }
    }
    Ok(config)
}

/// A running `kubectl port-forward`, for a user whose role does not allow the request of Rens. It stops when this is dropped.
pub struct KubectlForward {
    child: Child,
    /// The port on this computer.
    pub port: u16,
}

impl KubectlForward {
    /// `target` is `pod/name` or `service/name`. The local port 0 means any free one.
    pub async fn start(cli: &Cli, namespace: &str, target: &str, port: &str, local: u16, addresses: &str) -> Result<Self> {
        let local = if local == 0 { String::new() } else { local.to_string() };
        let (ports, address) = (format!("{local}:{port}"), format!("--address={addresses}"));
        let args = ["port-forward", "-n", namespace, target, &ports, &address];
        let mut child = cli.command(&args).spawn().map_err(|e| cli.not_started(&e))?;
        let (Some(stdout), Some(mut stderr)) = (child.stdout.take(), child.stderr.take()) else {
            return Err(Error::Command("kubectl has no output".into()));
        };
        let mut lines = BufReader::new(stdout).lines();
        let first = tokio::time::timeout(Duration::from_secs(15), lines.next_line()).await;
        let port = match first {
            Ok(Ok(Some(line))) => local_port(&line).ok_or_else(|| Error::Command(format!("kubectl port-forward printed: {line}"))),
            Ok(_) => {
                let mut text = Vec::new();
                // The error text is short. More than this is not useful in a notification.
                let _ = tokio::time::timeout(Duration::from_secs(2), (&mut stderr).take(4096).read_to_end(&mut text)).await;
                Err(Error::Command(String::from_utf8_lossy(&text).trim().to_owned()))
            }
            Err(_) => Err(Error::Command("kubectl port-forward did not start in 15 s".into())),
        }?;
        // kubectl prints a line for each connection. A full pipe would stop it.
        RUNTIME.spawn(async move { while let Ok(Some(_)) = lines.next_line().await {} });
        RUNTIME.spawn(async move { tokio::io::copy(&mut stderr, &mut tokio::io::sink()).await });
        Ok(Self { child, port })
    }

    pub fn is_running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }
}

/// `Forwarding from 127.0.0.1:41000 -> 8080` or `Forwarding from [::1]:41000 -> 8080`.
fn local_port(line: &str) -> Option<u16> {
    let address = line.strip_prefix("Forwarding from ")?.split_once(" -> ")?.0;
    address.rsplit_once(':')?.1.parse().ok()
}

static PENDING: Mutex<Vec<JoinHandle<()>>> = Mutex::new(Vec::new());

/// Runs work that the app waits for before it quits, such as the removal of a pod.
pub fn before_quit(work: impl Future<Output = ()> + Send + 'static) {
    let mut pending = PENDING.lock().unwrap_or_else(PoisonError::into_inner);
    pending.retain(|task| !task.is_finished());
    pending.push(RUNTIME.spawn(work));
}

/// Waits a short time for the work given to `before_quit`.
pub fn finish() {
    let pending = std::mem::take(&mut *PENDING.lock().unwrap_or_else(PoisonError::into_inner));
    if !pending.is_empty() {
        // The app quits after this in any case.
        let _ = RUNTIME.block_on(async { tokio::time::timeout(Duration::from_secs(5), futures::future::join_all(pending)).await });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::tests::TempDir;
    use crate::kubeconfig;
    #[cfg(unix)]
    use crate::shell_env::without_terminal;

    /// Only these shells have startup scripts generated by `Cli::shell`.
    #[cfg(unix)]
    fn installed_shells() -> impl Iterator<Item = (&'static str, String)> {
        ["bash", "zsh"].into_iter().filter_map(|name| {
            let path = find(name, &Env::new())?;
            Some((name, path.to_str()?.to_owned()))
        })
    }

    #[cfg(windows)]
    #[test]
    fn windows_shell_uses_the_cluster_and_finds_executables() {
        let dir = TempDir::new("shell");
        let tools = dir.0.join("program files");
        std::fs::create_dir_all(&tools).unwrap();
        let kubectl = tools.join("kubectl.exe");
        std::fs::write(&kubectl, b"").unwrap();
        let env = Env::from([("PATH".into(), std::env::var("PATH").unwrap())]);
        let cli = Cli::with(&Kubeconfig::default(), kubectl.clone(), None, env.clone(), env).unwrap();
        let (args, env) = cli.shell("cmd.exe").unwrap();
        assert!(args.is_empty());
        assert_eq!(find("kubectl", &env), Some(kubectl));
        assert_eq!(env["KUBECONFIG"], cli.kubeconfig.display().to_string());
    }

    #[cfg(unix)]
    #[test]
    fn a_shell_keeps_the_cluster() {
        let dir = TempDir::new("shell");
        let home = dir.0.join("home of 'me'");
        std::fs::create_dir_all(&home).unwrap();
        for name in [".zshenv", ".zprofile", ".zshrc", ".zlogin", ".bash_profile"] {
            std::fs::write(home.join(name), format!("export KUBECONFIG=/wrong SEEN=\"$SEEN {name}\"\n")).unwrap();
        }
        let own = dir.0.join("own");
        std::fs::create_dir_all(&own).unwrap();
        let config = own.join("kubeconfig");
        let env = Env::from([("HOME".to_owned(), home.display().to_string()), ("PATH".to_owned(), "/usr/bin:/bin".to_owned()), ("TERM".to_owned(), "dumb".to_owned())]);
        let cli = Cli { kubeconfig: config.clone(), kubectl: "kubectl".into(), helm: None, namespace: "default".into(), helm_env: env.clone(), env };
        for (name, shell) in installed_shells() {
            let (args, mut env) = cli.shell(&shell).unwrap();
            let (seen, history) = if name == "zsh" {
                // Simulate the global zshrc putting history in the temporary ZDOTDIR, even on systems without a default HISTFILE.
                env.insert("HISTFILE".into(), own.join(".zsh_history").display().to_string());
                (" .zshenv .zprofile .zshrc .zlogin", ".zsh_history")
            } else {
                (" .bash_profile", ".bash_history")
            };
            let mut command = std::process::Command::new(&shell);
            let mut child = without_terminal(&mut command).args(args).arg("-i").env_clear().envs(env).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
            std::io::Write::write_all(&mut child.stdin.take().unwrap(), b"echo \"=$KUBECONFIG=$SEEN=$HISTFILE=$ZDOTDIR\"\n").unwrap();
            let output = child.wait_with_output().unwrap();
            let text = String::from_utf8_lossy(&output.stdout).into_owned();
            let line = text.lines().rev().find(|l| l.contains("=/")).unwrap_or_default();
            assert!(line.contains(&format!("={}={seen}={}/{history}", config.display(), home.display())), "{shell}: {text}");
            assert!(!line.ends_with("/own"), "{shell}: {text}");
        }
    }

    #[test]
    fn a_private_folder_is_new_and_goes_with_its_program() {
        let dir = TempDir::new("cli-folder");
        let first = new_folder(&dir.0).unwrap();
        // Another user made the next ones before Rens.
        let number: u32 = first.display().to_string().rsplit('-').next().unwrap().parse().unwrap();
        let name = |pid: &str, number: u32| dir.0.join(format!("rens-{pid}-{number}"));
        let own = std::process::id().to_string();
        for next in number + 1..number + 20 {
            std::fs::create_dir(name(&own, next)).unwrap();
        }
        let second = new_folder(&dir.0).unwrap();
        assert!(second.display().to_string().rsplit('-').next().unwrap().parse::<u32>().unwrap() >= number + 20);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&second).unwrap().permissions().mode() & 0o777, 0o700);
        }
        for other in ["rens-7-1", "rens-x-1", "rens", "state"] {
            std::fs::create_dir(dir.0.join(other)).unwrap();
        }
        delete_old(&dir.0, |pid| pid == "7");
        assert!(!name("7", 1).exists() && second.exists() && dir.0.join("rens-x-1").exists() && dir.0.join("state").exists());
    }

    #[test]
    fn the_private_kubeconfig() {
        let dir = TempDir::new("cli");
        let path = dir.0.join("config");
        let text = "
apiVersion: v1
kind: Config
current-context: other
clusters:
- {name: c, cluster: {server: 'https://one', certificate-authority: ca.crt}}
- {name: d, cluster: {server: 'https://two'}}
users:
- {name: u, user: {token: s3cret, exec: {apiVersion: client.authentication.k8s.io/v1, command: ./bin/login, args: [a]}}}
- {name: v, user: {token: other-secret}}
contexts:
- {name: one, context: {cluster: c, user: u, namespace: n}}
- {name: other, context: {cluster: d, user: v}}
";
        std::fs::write(&path, text).unwrap();
        let mut settings = ClusterSettings::default();
        settings.preferences.https_proxy = "http://127.0.0.1:1".into();
        settings.preferences.kubectl_path = "/bin/echo".into();
        let env = Env::from([("PATH".into(), "/bin".into())]);
        let cli = Cli::new(&kubeconfig::read(&path).unwrap(), &path, "one", &settings, &Preferences::default(), &env, &Loaded::default()).unwrap();
        let own = std::fs::read_to_string(&cli.kubeconfig).unwrap();
        assert!(own.contains("s3cret") && !own.contains("other-secret") && !own.contains("https://two"), "{own}");
        let parsed: Value = serde_json::from_str(&own).unwrap();
        assert_eq!(parsed["clusters"][0]["cluster"]["certificate-authority"], dir.0.join("ca.crt").display().to_string());
        assert_eq!(parsed["clusters"][0]["cluster"]["proxy-url"], "http://127.0.0.1:1");
        assert_eq!(parsed["current-context"], "one");
        assert_eq!(parsed["users"][0]["user"]["exec"]["command"], dir.0.join("./bin/login").display().to_string());
        assert_eq!(cli.namespace, "n");
        assert_eq!(cli.env["KUBECONFIG"], cli.kubeconfig.display().to_string());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&cli.kubeconfig).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let file = cli.kubeconfig.clone();
        drop(cli);
        assert!(!file.exists() && !file.parent().unwrap().exists());
        assert!(Cli::new(&kubeconfig::read(&path).unwrap(), &path, "none", &settings, &Preferences::default(), &env, &Loaded::default()).is_err());
        settings.preferences.kubectl_path.clear();
        assert!(Cli::new(&kubeconfig::read(&path).unwrap(), &path, "one", &settings, &Preferences::default(), &Env::from([("PATH".into(), "/none".into())]), &Loaded::default()).is_err());
    }

    /// The start files of the user can change `PATH`. The loaded kubectl must still be the first one.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_shell_finds_the_loaded_kubectl() {
        let dir = TempDir::new("cli shell");
        let loaded = Loaded { kubectl: dir.0.join("own/kubectl").display().to_string(), helm: String::new() };
        for file in [".zshrc", ".bash_profile"] {
            std::fs::write(dir.0.join(file), "export PATH=/usr/bin:/bin KUBECONFIG=/wrong\n").unwrap();
        }
        let path = dir.0.join("config");
        std::fs::write(&path, "{contexts: [{name: one, context: {cluster: c, user: u}}], clusters: [{name: c, cluster: {server: 'https://one'}}]}").unwrap();
        let env = Env::from([("PATH".into(), "/bin".into()), ("HOME".into(), dir.0.display().to_string())]);
        let cli = Cli::new(&kubeconfig::read(&path).unwrap(), &path, "one", &ClusterSettings::default(), &Preferences::default(), &env, &loaded).unwrap();
        for (_, shell) in installed_shells() {
            let (args, env) = cli.shell(&shell).unwrap();
            let mut command = std::process::Command::new(&shell);
            let output = without_terminal(&mut command).args(args).args(["-i", "-c", "echo \"$PATH $KUBECONFIG\""]).env_clear().envs(env).output().unwrap();
            let said = String::from_utf8_lossy(&output.stdout).into_owned();
            assert_eq!(said.trim(), format!("{}/own:/usr/bin:/bin {}", dir.0.display(), cli.kubeconfig.display()), "{shell}: {}", String::from_utf8_lossy(&output.stderr));
        }
    }

    #[test]
    fn port_of_a_forward() {
        assert_eq!(local_port("Forwarding from 127.0.0.1:41000 -> 8080"), Some(41000));
        assert_eq!(local_port("Forwarding from [::1]:41000 -> 8080"), Some(41000));
        assert_eq!(local_port("error: x"), None);
    }
}
