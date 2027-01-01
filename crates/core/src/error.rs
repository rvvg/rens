use std::fmt;

use kube::client::AuthError;

/// Every failure `rens-core` reports. The text is shown to the user as is.
#[derive(Debug)]
pub enum Error {
    Theme(String),
    Kubeconfig(String),
    Kube(String),
    /// The cluster does not accept the user, or a program did not get the credentials.
    Login(String),
    /// The user may not do this.
    Forbidden(String),
    /// Somebody else changed the object at the same time. The text says what they changed.
    Conflict(String),
    /// The object does not exist, or it ended for good.
    Gone(String),
    /// The kubeconfig has another address for this cluster now.
    Moved(String),
    Io(std::io::Error),
    Command(String),
    Invalid(String),
}

pub type Result<T> = std::result::Result<T, Error>;

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Theme(m) => write!(f, "theme: {m}"),
            Self::Kubeconfig(m) => write!(f, "kubeconfig: {m}"),
            Self::Kube(m) | Self::Login(m) | Self::Forbidden(m) | Self::Conflict(m) | Self::Gone(m) | Self::Moved(m) | Self::Command(m) | Self::Invalid(m) => f.write_str(m),
            Self::Io(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

/// The error of the login. When kube renews a token, it puts this error into another one.
pub(crate) fn login_error(error: &kube::Error) -> Option<&AuthError> {
    let mut cause: Option<&(dyn std::error::Error + 'static)> = Some(error);
    while let Some(error) = cause {
        if let Some(error) = error.downcast_ref() {
            return Some(error);
        }
        cause = error.source();
    }
    None
}

impl From<kube::Error> for Error {
    fn from(e: kube::Error) -> Self {
        if let kube::Error::Api(status) = &e
            && status.code == 401
        {
            // The server itself often says only one word.
            return Self::Login(format!("The API server answered 401: {}", if status.message.is_empty() { "Unauthorized" } else { &status.message }));
        }
        // The text of the server is complete. The rest of the status is noise for a reader.
        if let kube::Error::Api(status) = &e
            && !status.message.is_empty()
        {
            let text = status.message.clone();
            return match status.code {
                403 => Self::Forbidden(text),
                404 => Self::Gone(text),
                _ => Self::Kube(text),
            };
        }
        // The `Display` of this one prints the output of the plugin as a list of bytes.
        let login = login_error(&e);
        if let Some(AuthError::AuthExecRun { cmd, out }) = login {
            let stderr = String::from_utf8_lossy(&out.stderr);
            return Self::Login(format!("{cmd} could not get credentials ({}): {}", out.status, stderr.trim()));
        }
        // The `Display` of kube errors leaves the cause out, such as the stderr of an exec plugin.
        let mut text = e.to_string();
        let mut source = std::error::Error::source(&e);
        while let Some(cause) = source {
            let cause_text = cause.to_string();
            if !text.contains(&cause_text) {
                text.push_str(": ");
                text.push_str(&cause_text);
            }
            source = cause.source();
        }
        if login.is_some() { Self::Login(text) } else { Self::Kube(text) }
    }
}
