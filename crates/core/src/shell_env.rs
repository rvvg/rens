//! The environment of the login shell. An app started from Finder has a short `PATH`,
//! so credential plugins such as `aws` would not be found without it.

use std::collections::BTreeMap;
#[cfg(unix)]
use std::process::Stdio;
#[cfg(unix)]
use std::time::Duration;

#[cfg(unix)]
use tokio::io::{AsyncReadExt, AsyncWriteExt};
#[cfg(unix)]
use tokio::process::Command;

#[cfg(unix)]
use crate::Error;
use crate::Result;

pub type Env = BTreeMap<String, String>;

#[cfg(any(unix, test))]
const MARK: &str = "__rens_env__";
#[cfg(unix)]
const OUTPUT_LIMIT: u64 = 16 << 20;

/// Use the same shell for environment discovery and both kinds of local terminal.
pub fn shell_path(configured: &str) -> String {
    if !configured.is_empty() {
        return configured.to_owned();
    }
    #[cfg(windows)]
    {
        std::env::var("COMSPEC").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "cmd.exe".into())
    }
    #[cfg(unix)]
    {
        use nix::unistd::{Uid, User};
        unix_shell(std::env::var_os("SHELL").map(Into::into), || {
            User::from_uid(Uid::current()).ok().flatten().map(|user| user.shell)
        })
    }
}

#[cfg(unix)]
fn unix_shell(inherited: Option<std::path::PathBuf>, account: impl FnOnce() -> Option<std::path::PathBuf>) -> String {
    use nix::unistd::{AccessFlags, access};
    let executable = |path: &std::path::PathBuf| path.is_absolute() && path.is_file() && access(path, AccessFlags::X_OK).is_ok();
    inherited.filter(executable).or_else(|| account().filter(executable))
        .and_then(|path| path.into_os_string().into_string().ok())
        .unwrap_or_else(|| "/bin/sh".into())
}

/// Windows GUI apps inherit the user's environment directly.
#[cfg(windows)]
pub async fn load(_shell: Option<&str>) -> Result<Env> {
    let mut env = Env::new();
    for (name, value) in std::env::vars_os() {
        if let (Ok(name), Ok(value)) = (name.into_string(), value.into_string()) {
            let key = if name.eq_ignore_ascii_case("PATH") { "PATH".to_owned() } else { name };
            env.insert(key, value);
        }
    }
    Ok(env)
}

/// The environment of the login shell, or the one of Rens when the shell does not give it.
/// The error is only a warning: a cluster without a credential plugin needs nothing from the shell.
pub async fn load_or_own(shell: Option<&str>) -> (Env, Option<crate::Error>) {
    let (env, error) = match load(shell).await {
        Ok(env) => (env, None),
        Err(error) => {
            let own = std::env::vars_os().filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)));
            (own.collect(), Some(error))
        }
    };
    #[cfg(unix)]
    let env = {
        // The start-up files can replace the `PATH` that Rens got from a terminal.
        let own = std::env::var_os("PATH").unwrap_or_default();
        let known = KNOWN.iter().map(|folder| crate::files::home().join(folder));
        let mut env = env;
        add_folders(&mut env, std::env::split_paths(&own).chain(known));
        env
    };
    (env, error)
}

/// Where Homebrew and the installer of gcloud put credential plugins. A path without a slash at the start is in the home folder.
/// The start-up files can add these folders only in a terminal, and then an app from Finder does not get them.
#[cfg(unix)]
const KNOWN: [&str; 5] = ["/opt/homebrew/bin", "/usr/local/bin", "/opt/homebrew/share/google-cloud-sdk/bin", "/usr/local/share/google-cloud-sdk/bin", "google-cloud-sdk/bin"];

/// Puts the folders that exist at the end of `PATH`, so the choice of the user stays first.
/// The whole `PATH` changes and not only the path of the plugin, because `gke-gcloud-auth-plugin` starts `gcloud`.
#[cfg(unix)]
fn add_folders(env: &mut Env, folders: impl Iterator<Item = std::path::PathBuf>) {
    let path = env.get("PATH").cloned().unwrap_or_default();
    let mut all: Vec<_> = std::env::split_paths(&path).filter(|_| !path.is_empty()).collect();
    for folder in folders {
        if folder.is_dir() && !all.contains(&folder) {
            all.push(folder);
        }
    }
    // A folder with a colon in its name cannot be in `PATH`. Then the old one stays.
    if let Some(path) = std::env::join_paths(all).ok().and_then(|path| path.into_string().ok()) {
        env.insert("PATH".into(), path);
    }
}

/// An interactive shell must not take the terminal that Rens, or a test of it, was started from.
/// A new process group is not enough: zsh finds the terminal through `/dev/tty` and stops until it is in the foreground.
/// A new session has no terminal.
#[cfg(unix)]
pub(crate) fn without_terminal(command: &mut std::process::Command) -> &mut std::process::Command {
    use std::os::unix::process::CommandExt;
    // SAFETY: the closure runs between fork and exec, and `setsid` is async-signal-safe and allocates nothing.
    unsafe { command.pre_exec(|| nix::unistd::setsid().map(drop).map_err(Into::into)) }
}

/// Runs the shell of the user and reads what its start-up files export.
#[cfg(unix)]
pub async fn load(shell: Option<&str>) -> Result<Env> {
    let shell = shell_path(shell.unwrap_or_default());
    let limit = Duration::from_secs(30);
    let read = async {
        for in_arguments in [true, false] {
            // A start-up file that ends with `exec fish` loses the arguments, but the next shell still reads the input.
            // The input is second, because security software can take a shell that reads commands from a pipe for an attack.
            if let Some(env) = ask(&shell, in_arguments).await.map_err(|e| Error::Command(format!("cannot start {shell}: {e}")))? {
                return Ok(env);
            }
        }
        Err(Error::Command(format!("{shell} did not print its environment")))
    };
    tokio::time::timeout(limit, read).await.map_err(|_| Error::Command(format!("{shell} did not finish in {} s. Check its start-up files.", limit.as_secs())))?
}

/// `None` when the shell ends without its environment.
#[cfg(unix)]
async fn ask(shell: &str, in_arguments: bool) -> std::io::Result<Option<Env>> {
    // `sh` makes this one simple command, which nushell and PowerShell also understand.
    // The `env` of macOS 11 and of the first releases of macOS 12 has no `-0`.
    let script = format!("/bin/sh -c 'echo {MARK}; /usr/bin/env -0 || /usr/bin/env; echo {MARK}'");
    let mut command = Command::new(shell);
    // csh and tcsh accept `-l` only without other flags.
    match (shell.ends_with("csh"), in_arguments) {
        (true, true) => command.args(["-ic", &script]),
        (true, false) => command.arg("-l"),
        (false, true) => command.args(["-l", "-i", "-c", &script]),
        (false, false) => command.args(["-l", "-i"]),
    };
    command
        // These stop the shell integrations that would start another program.
        .envs([("ITERM_SHELL_INTEGRATION_INSTALLED", "1"), ("TERM", "screen-256color-bce"), ("VSCODE_SHELL_INTEGRATION", "1")])
        .current_dir(crate::files::home())
        .stdin(if in_arguments { Stdio::null() } else { Stdio::piped() })
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    without_terminal(command.as_std_mut());
    let mut child = command.spawn()?;
    if let Some(mut input) = child.stdin.take() {
        // The space keeps the command out of the history. A shell that has already ended gives no environment below.
        _ = input.write_all(format!(" {script}\n").as_bytes()).await;
    }
    let Some(output) = child.stdout.take() else { return Ok(None) };
    let (mut output, mut text) = (output.take(OUTPUT_LIMIT), Vec::new());
    // Not up to the end of the output: a program that the start-up files leave in the background can keep it open.
    while output.read_buf(&mut text).await? > 0 {
        if let Some(env) = parse(&text) {
            // The drop of the child kills it, and a shell can still write its history now.
            _ = tokio::time::timeout(Duration::from_secs(1), child.wait()).await;
            return Ok(Some(env));
        }
    }
    Ok(None)
}

/// The shell may print greetings before and after the variables. Without `PATH` this is not an environment.
#[cfg(any(unix, test))]
fn parse(output: &[u8]) -> Option<Env> {
    let text = String::from_utf8_lossy(output);
    let (_, rest) = text.split_once(&format!("{MARK}\n"))?;
    let (vars, _) = rest.rsplit_once(MARK)?;
    let ours = ["ITERM_SHELL_INTEGRATION_INSTALLED", "TERM", "VSCODE_SHELL_INTEGRATION", "SHLVL", "_", "PWD", "OLDPWD"];
    // shortcut: without `-0` a value with several lines keeps only its first line, until Rens needs macOS 12.4.
    let has_zeros = vars.contains('\0');
    let is_name = |key: &str| has_zeros || !key.is_empty() && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    let env: Env = vars
        .split(if has_zeros { '\0' } else { '\n' })
        .filter_map(|v| v.split_once('='))
        .filter(|(key, _)| !ours.contains(key) && is_name(key))
        .map(|(key, value)| (key.into(), value.into()))
        .collect();
    env.contains_key("PATH").then_some(env)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_with_noise() {
        let env = parse(b"hello\n__rens_env__\nPATH=/a:/b\0MULTI=1\n2=3\0TERM=x\0EMPTY=\0__rens_env__\nbye").unwrap();
        assert_eq!(env.get("PATH").unwrap(), "/a:/b");
        assert_eq!(env.get("MULTI").unwrap(), "1\n2=3");
        assert_eq!(env.get("EMPTY").unwrap(), "");
        assert!(!env.contains_key("TERM"));
        assert!(parse(b"no marks").is_none());
        assert!(parse(b"__rens_env__\nPATH=/a").is_none());
        // An `env` that failed.
        assert!(parse(b"__rens_env__\n__rens_env__\n").is_none());
    }

    #[test]
    fn output_of_an_old_env() {
        let env = parse(b"__rens_env__\nPATH=/a:/b\nMULTI=1\nBASH_FUNC_x%%=() { echo\n}\nTERM=x\nLAST=a=b\n__rens_env__\n").unwrap();
        let all: Vec<_> = env.iter().map(|(key, value)| (key.as_str(), value.as_str())).collect();
        assert_eq!(all, [("LAST", "a=b"), ("MULTI", "1"), ("PATH", "/a:/b")]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn start_up_files_that_get_in_the_way() {
        let dir = crate::files::tests::TempDir::new("start-up");
        let shell = |name: &str, start: &str| {
            let path = dir.0.join(name);
            let text = format!("#!/bin/sh\nexport FOUND={name}\n{start}\nexec /bin/sh \"$@\"\n");
            // Another process writes the file. Linux does not start a file that this one has open, and a fork of another test can keep it open.
            let written = std::process::Command::new("/bin/sh").args(["-c", "printf %s \"$1\" > \"$0\" && chmod 700 \"$0\""]).arg(&path).arg(text).status();
            assert!(written.unwrap().success());
            path.display().to_string()
        };
        let start = std::time::Instant::now();
        // The program in the background keeps the output open.
        let background = shell("background", "sleep 20 &");
        assert_eq!(load(Some(&background)).await.unwrap()["FOUND"], "background");
        // The next shell does not get the command from the arguments.
        let other = shell("other", "exec /bin/sh -i");
        assert_eq!(load(Some(&other)).await.unwrap()["FOUND"], "other");
        assert!(load(Some(&shell("silent", "exit 0"))).await.is_err());
        assert!(start.elapsed() < Duration::from_secs(15));
    }

    #[cfg(unix)]
    #[test]
    fn shell_selection_respects_the_account_and_missing_executables() {
        assert_eq!(shell_path("/custom/shell"), "/custom/shell");
        let valid = std::env::current_exe().unwrap();
        let fallback = || Some(valid.clone());
        assert_eq!(unix_shell(Some(valid.clone()), || panic!("unexpected lookup")), valid.to_str().unwrap());
        assert_eq!(unix_shell(None, fallback), valid.to_str().unwrap());
        assert_eq!(unix_shell(Some("/no/such/shell".into()), fallback), valid.to_str().unwrap());
        assert_eq!(unix_shell(None, || None), "/bin/sh");
    }

    #[cfg(unix)]
    #[test]
    fn known_folders_come_last_and_once() {
        let dir = crate::files::tests::TempDir::new("known-folders");
        let sdk = dir.0.join("google-cloud-sdk/bin");
        std::fs::create_dir_all(&sdk).unwrap();
        let added = |path: Option<&str>| {
            let mut env: Env = path.map(|path| ("PATH".to_owned(), path.to_owned())).into_iter().collect();
            add_folders(&mut env, [sdk.clone(), dir.0.join("missing")].into_iter());
            env["PATH"].clone()
        };
        let sdk = sdk.display();
        assert_eq!(added(Some("/usr/bin:/bin")), format!("/usr/bin:/bin:{sdk}"));
        assert_eq!(added(Some(&format!("{sdk}:/bin"))), format!("{sdk}:/bin"));
        // An empty entry means the current folder.
        assert_eq!((added(None), added(Some(""))), (sdk.to_string(), sdk.to_string()));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_real_shell() {
        assert!(load(None).await.unwrap().contains_key("PATH"));
        assert!(load(Some("/bin/sh")).await.unwrap().contains_key("PATH"));
        assert!(load(Some("/no/such/shell")).await.is_err());
        let (env, error) = load_or_own(Some("/no/such/shell")).await;
        assert!(env.contains_key("PATH") && error.is_some());
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn inherits_the_windows_search_path() {
        let env = load(None).await.unwrap();
        assert_eq!(env["PATH"], std::env::var("PATH").unwrap());
        assert_eq!(env.keys().filter(|k| k.eq_ignore_ascii_case("PATH")).count(), 1);
    }
}
