use std::fmt;

/// The result type of this crate.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Everything that can go wrong talking to a Pocket or handling its recordings.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The device was not seen advertising.
    #[error(
        "device {address} not found; make sure it is awake (press the button), nearby, \
         and not connected to the vendor app"
    )]
    DeviceNotFound {
        /// The address looked for.
        address: String,
    },
    /// There is no Bluetooth adapter, or it is off.
    #[error("no usable Bluetooth adapter: {0}")]
    NoAdapter(String),
    /// The device refused the session key.
    #[error("the device refused the session key")]
    KeyRejected,
    /// The device did not answer a command in time.
    #[error("the device did not answer {command}")]
    NoReply {
        /// The command, with any key hidden.
        command: String,
    },
    /// The connection dropped.
    #[error("the Bluetooth connection to the device was lost")]
    Disconnected,
    /// The Bluetooth link failed.
    #[error(transparent)]
    Link(#[from] LinkError),
    /// A file could not be read or written.
    #[error("{context}: {source}")]
    Io {
        /// What was being done.
        context: String,
        /// The underlying error.
        #[source]
        source: std::io::Error,
    },
    /// A value failed validation.
    #[error("invalid {what}: {value:?}")]
    Invalid {
        /// What kind of value.
        what: &'static str,
        /// The value (never a secret).
        value: String,
    },
    /// A download failed after every retry.
    #[error("download of {recording} failed after {attempts} attempt(s): {reason}")]
    DownloadFailed {
        /// Which recording.
        recording: String,
        /// How many attempts were made.
        attempts: u32,
        /// Why the last one failed.
        reason: String,
    },
    /// The WiFi transfer failed.
    #[error(transparent)]
    Wifi(#[from] crate::wifi::WifiError),
    /// This machine's WiFi could not be switched.
    #[error(transparent)]
    HostWifi(#[from] crate::wifi::HostWifiError),
    /// The device is not in a state to do this, e.g. a download while it records.
    #[error("cannot {action} while the Pocket is {}", state.to_string().to_lowercase())]
    WrongState {
        /// What was asked.
        action: String,
        /// What the device is doing.
        state: crate::types::DeviceState,
    },
    /// Another process holds the device lock.
    #[error("the device is in use by another pocket process ({holder}); wait for it to finish")]
    Locked {
        /// What the lock file says about its holder.
        holder: String,
    },
}

impl Error {
    /// An I/O error with what was being done.
    pub fn io(context: impl Into<String>, source: std::io::Error) -> Self {
        Self::Io {
            context: context.into(),
            source,
        }
    }

    /// True if the Bluetooth connection is gone, so nothing more can be sent on it.
    pub fn is_link_lost(&self) -> bool {
        matches!(self, Self::Disconnected | Self::Link(_))
    }
}

/// A failure of the Bluetooth link (or of the simulated one).
#[derive(Debug)]
pub struct LinkError {
    message: String,
    source: Option<Box<dyn std::error::Error + Send + Sync + 'static>>,
}

impl LinkError {
    /// A link error described by `message`.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            source: None,
        }
    }

    /// A link error caused by `source`.
    pub fn with_source(
        message: impl Into<String>,
        source: impl std::error::Error + Send + Sync + 'static,
    ) -> Self {
        Self {
            message: message.into(),
            source: Some(Box::new(source)),
        }
    }
}

impl fmt::Display for LinkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.source {
            Some(source) => write!(f, "{}: {source}", self.message),
            None => f.write_str(&self.message),
        }
    }
}

impl std::error::Error for LinkError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source
            .as_deref()
            .map(|s| s as &(dyn std::error::Error + 'static))
    }
}
