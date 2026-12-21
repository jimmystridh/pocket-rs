//! The config file and where things live.
//!
//! Values resolve flag > environment > config file > default. The file is TOML, edited
//! in place with `toml_edit` so comments and order survive, written atomically and
//! readable by the owner only: it holds the session key, which is also the device's WiFi
//! password.

use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use pocket_voice_recorder::SessionKey;
use pocket_voice_recorder::store::Layout;
use pocket_voice_recorder::wifi::host::BackendKind;
use toml_edit::{DocumentMut, Item, value};

/// The application's folder name under the config and state directories.
pub const APP: &str = "pocket-voice-recorder";

/// The environment, as far as this program reads it. Tests pass their own.
#[derive(Debug, Clone, Default)]
pub struct Vars(HashMap<String, String>);

impl Vars {
    /// The process environment, without what is not Unicode.
    pub fn from_env() -> Self {
        Self::from_os(std::env::vars_os())
    }

    fn from_os(vars: impl IntoIterator<Item = (OsString, OsString)>) -> Self {
        Self(
            vars.into_iter()
                .filter_map(|(name, value)| {
                    Some((name.into_string().ok()?, value.into_string().ok()?))
                })
                .collect(),
        )
    }

    /// A non-empty variable.
    pub fn get(&self, name: &str) -> Option<&str> {
        self.0
            .get(name)
            .map(String::as_str)
            .filter(|v| !v.is_empty())
    }

    /// Sets a variable (for tests).
    #[must_use]
    pub fn with(mut self, name: &str, value: impl Into<String>) -> Self {
        self.0.insert(name.to_owned(), value.into());
        self
    }

    fn home(&self) -> Option<PathBuf> {
        self.get("HOME")
            .or_else(|| self.get("USERPROFILE"))
            .map(PathBuf::from)
    }

    /// `~` and `~/…` expanded.
    pub fn expand(&self, path: &Path) -> PathBuf {
        let Ok(rest) = path.strip_prefix("~") else {
            return path.to_owned();
        };
        self.home()
            .map_or_else(|| path.to_owned(), |home| home.join(rest))
    }

    fn base(&self, xdg: &str, windows: &str, fallback: &str) -> Result<PathBuf> {
        if cfg!(windows)
            && let Some(dir) = self.get(windows)
        {
            return Ok(PathBuf::from(dir));
        }
        if let Some(dir) = self.get(xdg).filter(|d| Path::new(d).is_absolute()) {
            return Ok(PathBuf::from(dir));
        }
        let home = self
            .home()
            .ok_or_else(|| anyhow!("cannot tell the home folder: HOME is not set"))?;
        Ok(home.join(fallback))
    }

    /// `$XDG_CONFIG_HOME/pocket-voice-recorder/config.toml` (`~/.config` on macOS too,
    /// `%APPDATA%` on Windows), or `POCKET_CONFIG`.
    pub fn config_path(&self) -> Result<PathBuf> {
        if let Some(path) = self.get("POCKET_CONFIG") {
            return Ok(self.expand(Path::new(path)));
        }
        Ok(self
            .base("XDG_CONFIG_HOME", "APPDATA", ".config")?
            .join(APP)
            .join("config.toml"))
    }

    /// Where a running agent listens: `POCKET_AGENT_SOCKET`, or `agent.sock` beside the
    /// device lock.
    pub fn agent_socket(&self) -> Result<PathBuf> {
        if let Some(path) = self.get("POCKET_AGENT_SOCKET") {
            return Ok(self.expand(Path::new(path)));
        }
        Ok(self.lock_path()?.with_file_name("agent.sock"))
    }

    /// Where an agent writes the live copy of a recording under way: `live/` beside the
    /// device lock.
    pub fn live_dir(&self) -> Result<PathBuf> {
        Ok(self.lock_path()?.with_file_name("live"))
    }

    /// `$XDG_STATE_HOME/pocket-voice-recorder/device.lock` (`%LOCALAPPDATA%` on Windows).
    pub fn lock_path(&self) -> Result<PathBuf> {
        Ok(self
            .base("XDG_STATE_HOME", "LOCALAPPDATA", ".local/state")?
            .join(APP)
            .join("device.lock"))
    }
}

/// A key the config file knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Setting {
    Address,
    SessionKey,
    OutputDir,
    OutputLayout,
    WifiBackend,
    WifiIface,
}

impl Setting {
    pub const ALL: [Self; 6] = [
        Self::Address,
        Self::SessionKey,
        Self::OutputDir,
        Self::OutputLayout,
        Self::WifiBackend,
        Self::WifiIface,
    ];

    /// `(table, key)` in the file.
    pub fn path(self) -> (&'static str, &'static str) {
        match self {
            Self::Address => ("device", "address"),
            Self::SessionKey => ("device", "session_key"),
            Self::OutputDir => ("output", "directory"),
            Self::OutputLayout => ("output", "layout"),
            Self::WifiBackend => ("wifi", "backend"),
            Self::WifiIface => ("wifi", "iface"),
        }
    }

    pub fn name(self) -> String {
        let (table, key) = self.path();
        format!("{table}.{key}")
    }

    pub fn is_secret(self) -> bool {
        self == Self::SessionKey
    }

    pub fn parse(name: &str) -> Result<Self> {
        Self::ALL
            .into_iter()
            .find(|k| k.name() == name)
            .ok_or_else(|| {
                let known: Vec<String> = Self::ALL.iter().map(|k| k.name()).collect();
                anyhow!("unknown key {name}; known keys: {}", known.join(", "))
            })
    }

    /// Checks a value before it is written.
    pub fn validate(self, value: &str) -> Result<()> {
        match self {
            Self::SessionKey => {
                value.parse::<SessionKey>()?;
            }
            Self::WifiBackend => {
                value.parse::<BackendKind>()?;
            }
            Self::OutputLayout => {
                value.parse::<Layout>()?;
            }
            Self::Address | Self::OutputDir | Self::WifiIface => {
                if value.trim().is_empty() {
                    bail!("{} cannot be empty; use `pocket config unset`", self.name());
                }
            }
        }
        Ok(())
    }
}

/// The config file, as read.
#[derive(Debug, Clone)]
pub struct ConfigFile {
    path: PathBuf,
    doc: DocumentMut,
    exists: bool,
}

impl ConfigFile {
    /// Reads `path`; a missing file is an empty config.
    pub fn load(path: &Path) -> Result<Self> {
        let (text, exists) = match fs::read_to_string(path) {
            Ok(text) => (text, true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (String::new(), false),
            Err(e) => return Err(e).with_context(|| format!("could not read {}", path.display())),
        };
        let doc = text.parse::<DocumentMut>().with_context(|| {
            format!(
                "{} does not parse; fix it by hand, or move it aside and run `pocket setup`",
                path.display()
            )
        })?;
        Ok(Self {
            path: path.to_owned(),
            doc,
            exists,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn exists(&self) -> bool {
        self.exists
    }

    pub fn get(&self, key: Setting) -> Option<&str> {
        let (table, name) = key.path();
        self.doc
            .get(table)
            .and_then(|t| t.get(name))
            .and_then(Item::as_str)
            .filter(|v| !v.is_empty())
    }

    pub fn set(&mut self, key: Setting, new: &str) {
        let (table, name) = key.path();
        let table = self.doc.entry(table).or_insert(toml_edit::table());
        table[name] = value(new);
    }

    pub fn unset(&mut self, key: Setting) {
        let (table, name) = key.path();
        if let Some(table) = self.doc.get_mut(table).and_then(Item::as_table_like_mut) {
            table.remove(name);
        }
    }

    /// Writes the file atomically, owner-only.
    pub fn save(&mut self) -> Result<()> {
        write_private(&self.path, self.doc.to_string().as_bytes())?;
        self.exists = true;
        Ok(())
    }
}

/// Writes `data` to `path` through a temporary file created owner-only, then renamed.
pub fn write_private(path: &Path, data: &[u8]) -> Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| anyhow!("{} has no folder", path.display()))?;
    fs::create_dir_all(dir).with_context(|| format!("could not create {}", dir.display()))?;
    let tmp = dir.join(format!(
        ".{}.{}.tmp",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("config"),
        std::process::id()
    ));
    let written = (|| {
        let mut file = create_private(&tmp)?;
        file.write_all(data)?;
        file.sync_all()?;
        fs::rename(&tmp, path)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written.with_context(|| format!("could not write {}", path.display()))
}

/// Creates a new file readable by its owner only, from the start.
pub fn create_private(path: &Path) -> std::io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

/// Settings after flags, environment and file are combined.
#[derive(Debug, Clone)]
pub struct Settings {
    pub address: Option<String>,
    key: Option<String>,
    pub output_dir: PathBuf,
    pub output_layout: Layout,
    pub wifi_backend: BackendKind,
    pub wifi_iface: Option<String>,
}

/// The default download folder.
pub const DEFAULT_OUTPUT_DIR: &str = "~/Pocket Recordings";

impl Settings {
    pub fn resolve(
        file: &ConfigFile,
        vars: &Vars,
        address: Option<&str>,
        key: Option<&str>,
    ) -> Result<Self> {
        let pick = |flag: Option<&str>, env: &str, key: Setting| {
            flag.filter(|v| !v.is_empty())
                .or_else(|| vars.get(env))
                .or_else(|| file.get(key))
                .map(str::to_owned)
        };
        let output_dir = pick(None, "POCKET_OUTPUT_DIR", Setting::OutputDir)
            .unwrap_or_else(|| DEFAULT_OUTPUT_DIR.to_owned());
        let output_layout = match pick(None, "POCKET_OUTPUT_LAYOUT", Setting::OutputLayout) {
            Some(name) => name
                .parse()
                .context("output.layout (POCKET_OUTPUT_LAYOUT or the config file)")?,
            None => Layout::Dated,
        };
        let wifi_backend = match file.get(Setting::WifiBackend) {
            Some(name) => name
                .parse()
                .with_context(|| format!("wifi.backend in {}", file.path().display()))?,
            None => BackendKind::Auto,
        };
        Ok(Self {
            address: pick(address, "POCKET_ADDRESS", Setting::Address),
            key: pick(key, "POCKET_SESSION_KEY", Setting::SessionKey),
            output_dir: vars.expand(Path::new(&output_dir)),
            output_layout,
            wifi_backend,
            wifi_iface: file.get(Setting::WifiIface).map(str::to_owned),
        })
    }

    /// The device address, or how to set one.
    pub fn require_address(&self) -> Result<&str> {
        self.address.as_deref().ok_or_else(|| {
            anyhow!(
                "no device address; run `pocket setup` or pass --address \
                 (find it with `pocket scan`)"
            )
        })
    }

    /// The session key, or how to get one.
    pub fn require_key(&self) -> Result<SessionKey> {
        let key = self.key.as_deref().ok_or_else(|| {
            anyhow!(
                "no session key; run `pocket setup`, or `pocket pair` for a freshly reset \
                 device"
            )
        })?;
        key.parse::<SessionKey>()
            .context("the configured session key is not valid")
    }

    pub fn has_key(&self) -> bool {
        self.key.is_some()
    }

    /// The download folder, or `flag` if given.
    pub fn output_dir(&self, flag: Option<&Path>, vars: &Vars) -> PathBuf {
        flag.map_or_else(|| self.output_dir.clone(), |dir| vars.expand(dir))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars(home: &Path) -> Vars {
        Vars::default().with("HOME", home.to_string_lossy())
    }

    /// `path` made absolute on this system: on Windows that takes a drive.
    fn abs(path: &str) -> PathBuf {
        PathBuf::from(if cfg!(windows) {
            format!("C:{path}")
        } else {
            path.to_owned()
        })
    }

    fn with(vars: Vars, name: &str, path: &str) -> Vars {
        vars.with(name, abs(path).to_string_lossy())
    }

    #[cfg(unix)]
    #[test]
    fn a_variable_that_is_not_unicode_is_left_out() {
        use std::os::unix::ffi::OsStringExt as _;
        let vars = Vars::from_os([
            ("ODD".into(), OsString::from_vec(vec![0xff])),
            ("HOME".into(), "/home/me".into()),
        ]);
        assert_eq!(vars.get("ODD"), None);
        assert_eq!(vars.get("HOME"), Some("/home/me"));
    }

    #[test]
    fn the_config_lives_under_xdg_config_home() {
        let v = with(Vars::default(), "HOME", "/home/me");
        assert_eq!(
            v.config_path().unwrap(),
            abs("/home/me/.config/pocket-voice-recorder/config.toml")
        );
        let v = with(v, "XDG_CONFIG_HOME", "/cfg");
        assert_eq!(
            v.config_path().unwrap(),
            abs("/cfg/pocket-voice-recorder/config.toml")
        );
        let v = v.with("XDG_CONFIG_HOME", "relative/ignored");
        assert!(
            v.config_path()
                .unwrap()
                .starts_with(abs("/home/me/.config"))
        );
        let v = v.with("POCKET_CONFIG", "~/elsewhere.toml");
        assert_eq!(v.config_path().unwrap(), abs("/home/me/elsewhere.toml"));
        assert_eq!(
            with(Vars::default(), "HOME", "/h").lock_path().unwrap(),
            abs("/h/.local/state/pocket-voice-recorder/device.lock")
        );
    }

    #[test]
    fn flags_beat_the_environment_which_beats_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(
            &path,
            "[device]\naddress = \"FILE\"\nsession_key = \"FILEKEY000000000\"\n",
        )
        .unwrap();
        let file = ConfigFile::load(&path).unwrap();
        let v = vars(dir.path());
        let s = Settings::resolve(&file, &v, None, None).unwrap();
        assert_eq!(s.address.as_deref(), Some("FILE"));
        assert_eq!(s.require_key().unwrap().expose(), "FILEKEY000000000");
        let v = v
            .with("POCKET_ADDRESS", "ENV")
            .with("POCKET_SESSION_KEY", "ENVKEY0000000000");
        let s = Settings::resolve(&file, &v, None, None).unwrap();
        assert_eq!(s.address.as_deref(), Some("ENV"));
        assert_eq!(s.require_key().unwrap().expose(), "ENVKEY0000000000");
        let s = Settings::resolve(&file, &v, Some("FLAG"), Some("FLAGKEY000000000")).unwrap();
        assert_eq!(s.address.as_deref(), Some("FLAG"));
        assert_eq!(s.require_key().unwrap().expose(), "FLAGKEY000000000");
    }

    #[test]
    fn the_output_folder_defaults_under_home_and_expands_tilde() {
        let dir = tempfile::tempdir().unwrap();
        let file = ConfigFile::load(&dir.path().join("none.toml")).unwrap();
        assert!(!file.exists());
        let v = Vars::default().with("HOME", "/home/me");
        let s = Settings::resolve(&file, &v, None, None).unwrap();
        assert_eq!(s.output_dir, Path::new("/home/me/Pocket Recordings"));
        let v = v.with("POCKET_OUTPUT_DIR", "~/rec");
        let s = Settings::resolve(&file, &v, None, None).unwrap();
        assert_eq!(s.output_dir, Path::new("/home/me/rec"));
    }

    #[test]
    fn missing_values_say_how_to_set_them() {
        let dir = tempfile::tempdir().unwrap();
        let file = ConfigFile::load(&dir.path().join("none.toml")).unwrap();
        let s = Settings::resolve(&file, &vars(dir.path()), None, None).unwrap();
        assert!(
            s.require_address()
                .unwrap_err()
                .to_string()
                .contains("pocket setup")
        );
        assert!(
            s.require_key()
                .unwrap_err()
                .to_string()
                .contains("pocket pair")
        );
    }

    #[test]
    fn edits_keep_comments_and_the_file_is_private() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join("config.toml");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "# mine\n[device]\naddress = \"A\" # the desk one\n").unwrap();
        let mut file = ConfigFile::load(&path).unwrap();
        file.set(Setting::SessionKey, "ABCDEFGH12345678");
        file.set(Setting::OutputDir, "~/x");
        file.unset(Setting::Address);
        file.save().unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("# mine\n[device]\n"), "{text}");
        assert!(text.contains("session_key = \"ABCDEFGH12345678\""));
        assert!(text.contains("[output]\ndirectory = \"~/x\""));
        assert!(!text.contains("address"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let leftovers = fs::read_dir(path.parent().unwrap()).unwrap().count();
        assert_eq!(leftovers, 1);
    }

    #[test]
    fn empty_values_count_as_unset() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(
            &path,
            "[device]\naddress = \"FILE\"\nsession_key = \"FILEKEY000000000\"\n",
        )
        .unwrap();
        let file = ConfigFile::load(&path).unwrap();
        let v = vars(dir.path())
            .with("POCKET_ADDRESS", "")
            .with("POCKET_SESSION_KEY", "");
        let s = Settings::resolve(&file, &v, Some(""), Some("")).unwrap();
        assert_eq!(s.address.as_deref(), Some("FILE"));
        assert_eq!(s.require_key().unwrap().expose(), "FILEKEY000000000");
    }

    fn round_trip(value: &str) -> (String, String) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let mut file = ConfigFile::load(&path).unwrap();
        file.set(Setting::OutputDir, value);
        file.save().unwrap();
        let text = fs::read_to_string(&path).unwrap();
        let read = ConfigFile::load(&path).unwrap();
        (read.get(Setting::OutputDir).unwrap().to_owned(), text)
    }

    #[test]
    fn a_windows_path_survives_a_round_trip() {
        let path = r"C:\Users\me\Pocket";
        assert_eq!(round_trip(path).0, path);
    }

    #[test]
    fn control_characters_survive_a_round_trip() {
        for value in [
            r#"has "quotes""#,
            "line\nbreak",
            "carriage\rreturn",
            "tab\there",
            "mixed \"\\\" \n chaos",
            "null\0byte",
        ] {
            assert_eq!(round_trip(value).0, value, "{value:?}");
        }
    }

    #[test]
    fn a_value_cannot_add_sections() {
        let value = "x\"\n[api]\nanthropic_key = \"stolen";
        let (read, text) = round_trip(value);
        assert_eq!(read, value);
        let doc: DocumentMut = text.parse().unwrap();
        let tables: Vec<&str> = doc.iter().map(|(name, _)| name).collect();
        assert_eq!(tables, ["output"], "{text}");
    }

    #[test]
    fn a_broken_file_says_how_to_recover() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, "[device\n").unwrap();
        let error = ConfigFile::load(&path).unwrap_err();
        assert!(format!("{error:#}").contains("pocket setup"));
    }

    #[test]
    fn keys_are_validated() {
        assert_eq!(Setting::parse("device.address").unwrap(), Setting::Address);
        assert!(Setting::parse("device.adress").is_err());
        assert!(Setting::SessionKey.validate("bad&key").is_err());
        assert!(Setting::SessionKey.validate("ABCDEFGH12345678").is_ok());
        assert!(Setting::WifiBackend.validate("airport").is_err());
        assert!(Setting::WifiBackend.validate("networksetup").is_ok());
        assert!(Setting::OutputDir.validate(" ").is_err());
    }
}
