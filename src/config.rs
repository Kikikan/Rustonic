//! Settings file, environment overrides, secrets and validation.

use std::collections::{BTreeSet, HashSet};
use std::fmt;
use std::fs;
use std::net::{IpAddr, SocketAddr};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::time::Duration;

use axum::http::Uri;
use serde::de::{DeserializeOwned, Error as _};
use serde::{Deserialize, Deserializer};
use toml::{Table, Value};

use crate::access::{Access, explain};

const ENV_PREFIX: &str = "RUSTONIC_";

/// How the text of an environment variable becomes a TOML value.
#[derive(Clone, Copy)]
enum Kind {
    Text,
    List,
    Integer,
    Bool,
}

/// Every setting that an environment variable can override.
const OVERRIDES: &[(&str, Kind)] = &[
    ("public_url", Kind::Text),
    ("listen", Kind::Text),
    ("data_dir", Kind::Text),
    ("cache_dir", Kind::Text),
    ("trusted_proxies", Kind::List),
    ("scan.watch", Kind::Bool),
    ("scan.interval", Kind::Text),
    ("oidc.issuer", Kind::Text),
    ("oidc.client_id", Kind::Text),
    ("oidc.client_secret_file", Kind::Text),
    ("oidc.provider_name", Kind::Text),
    ("oidc.scopes", Kind::List),
    ("oidc.username_claim", Kind::Text),
    ("oidc.groups_claim", Kind::Text),
    ("oidc.admin_group", Kind::Text),
    ("oidc.allowed_group", Kind::Text),
    ("oidc.max_login_age", Kind::Text),
    ("scim.token_file", Kind::Text),
    ("transcoding.ffmpeg", Kind::Text),
    ("transcoding.max_jobs", Kind::Integer),
    ("transcoding.cache_size", Kind::Text),
    ("shares.access", Kind::Text),
    ("shares.allowed_group", Kind::Text),
    ("shares.default_expiry", Kind::Text),
    ("shares.max_expiry", Kind::Text),
    ("online.enabled", Kind::Bool),
    ("online.cache_size", Kind::Text),
    ("online.test_url", Kind::Text),
];

/// The highest value of `shares.max_expiry`, so that no link is forgotten for good.
const LONGEST_EXPIRY: Duration = Duration::from_secs(365 * 24 * 60 * 60);

/// A problem with the configuration. The message names the setting.
#[derive(Debug)]
pub struct ConfigError(String);

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ConfigError {}

fn invalid(setting: &str, problem: impl fmt::Display) -> ConfigError {
    ConfigError(format!("setting `{setting}`: {problem}"))
}

/// A secret read from a file. It has no `Debug` or `Display`, so it cannot be logged by accident.
#[derive(Default)]
pub struct Secret(String);

impl Secret {
    pub fn expose(&self) -> &str {
        &self.0
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Origin only, without a trailing slash.
    #[serde(deserialize_with = "origin")]
    pub public_url: String,
    #[serde(default = "default_listen")]
    pub listen: SocketAddr,
    #[serde(default = "default_data_dir")]
    pub data_dir: PathBuf,
    #[serde(default = "default_cache_dir")]
    pub cache_dir: PathBuf,
    #[serde(default)]
    pub trusted_proxies: Vec<Network>,
    #[serde(rename = "music_folder")]
    pub music_folders: Vec<MusicFolder>,
    #[serde(default)]
    pub scan: Scan,
    pub oidc: Oidc,
    pub scim: Option<Scim>,
    #[serde(default)]
    pub transcoding: Transcoding,
    #[serde(default)]
    pub shares: Shares,
    #[serde(default)]
    pub online: Online,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MusicFolder {
    pub name: String,
    pub path: PathBuf,
    /// The groups that may use the folder, or `None` for every user.
    pub groups: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Scan {
    pub watch: bool,
    #[serde(deserialize_with = "duration")]
    pub interval: Duration,
}

impl Default for Scan {
    fn default() -> Self {
        Self {
            watch: true,
            interval: Duration::from_secs(24 * 60 * 60),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Oidc {
    /// Kept exactly as written, because the issuer is compared exactly.
    #[serde(deserialize_with = "issuer")]
    pub issuer: String,
    pub client_id: String,
    client_secret_file: PathBuf,
    #[serde(skip)]
    pub client_secret: Secret,
    #[serde(default = "default_provider_name")]
    pub provider_name: String,
    #[serde(default = "default_scopes")]
    pub scopes: Vec<String>,
    #[serde(default = "default_username_claim")]
    pub username_claim: String,
    #[serde(default = "default_groups_claim")]
    pub groups_claim: String,
    pub admin_group: Option<String>,
    pub allowed_group: Option<String>,
    #[serde(default, deserialize_with = "optional_duration")]
    pub max_login_age: Option<Duration>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scim {
    token_file: PathBuf,
    #[serde(skip)]
    pub token: Secret,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Transcoding {
    pub ffmpeg: PathBuf,
    pub max_jobs: NonZeroUsize,
    /// In bytes.
    #[serde(deserialize_with = "size")]
    pub cache_size: u64,
}

impl Default for Transcoding {
    fn default() -> Self {
        Self {
            ffmpeg: PathBuf::from("ffmpeg"),
            max_jobs: NonZeroUsize::MIN.saturating_add(1),
            cache_size: 500_000_000,
        }
    }
}

/// Who may open shared links.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum ShareAccess {
    #[default]
    Off,
    /// Only people with an account.
    SignedIn,
    /// Everyone who has the link.
    Public,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Shares {
    pub access: ShareAccess,
    /// Who may share. Everyone, if it is not set.
    pub allowed_group: Option<String>,
    /// For shares whose app names no time.
    #[serde(deserialize_with = "duration")]
    pub default_expiry: Duration,
    #[serde(deserialize_with = "duration")]
    pub max_expiry: Duration,
}

impl Default for Shares {
    fn default() -> Self {
        Self {
            access: ShareAccess::Off,
            allowed_group: None,
            default_expiry: Duration::from_secs(7 * 24 * 60 * 60),
            max_expiry: Duration::from_secs(30 * 24 * 60 * 60),
        }
    }
}

impl Shares {
    /// Whether a user may share. `group` is the group for sharing that they are known to be in.
    pub fn allows(&self, group: Option<&str>) -> bool {
        self.access != ShareAccess::Off
            && (self.allowed_group.is_none() || self.allowed_group.as_deref() == group)
    }
}

/// Information about artists and albums from the internet.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Online {
    pub enabled: bool,
    /// For pictures, in bytes.
    #[serde(deserialize_with = "size")]
    pub cache_size: u64,
    /// Only for tests: a server that stands in for all services and ListenBrainz, at `{test_url}/{host}/{path}`.
    #[serde(deserialize_with = "optional_origin")]
    pub test_url: Option<String>,
}

impl Default for Online {
    fn default() -> Self {
        Self {
            enabled: false,
            cache_size: 200_000_000,
            test_url: None,
        }
    }
}

/// An IP address range such as `10.0.0.0/8`, or a single address.
pub struct Network {
    pub address: IpAddr,
    pub prefix: u8,
}

impl Network {
    /// IPv4 addresses written as IPv6 (`::ffff:10.0.0.1`) count as IPv4.
    pub fn contains(&self, address: IpAddr) -> bool {
        let (network, address, width) = match (self.address, address.to_canonical()) {
            (IpAddr::V4(network), IpAddr::V4(address)) => (
                u128::from(network.to_bits()),
                u128::from(address.to_bits()),
                32,
            ),
            (IpAddr::V6(network), IpAddr::V4(address)) => {
                (network.to_bits(), address.to_ipv6_mapped().to_bits(), 128)
            }
            (IpAddr::V6(network), IpAddr::V6(address)) => {
                (network.to_bits(), address.to_bits(), 128)
            }
            (IpAddr::V4(_), IpAddr::V6(_)) => return false,
        };
        // Only a prefix of 0 shifts by the full 128 bits, and it contains every address.
        (network ^ address)
            .checked_shr(width - u32::from(self.prefix))
            .unwrap_or(0)
            == 0
    }
}

fn default_listen() -> SocketAddr {
    SocketAddr::from(([0, 0, 0, 0], 4533))
}

fn default_data_dir() -> PathBuf {
    PathBuf::from("/data")
}

fn default_cache_dir() -> PathBuf {
    PathBuf::from("/cache")
}

fn default_provider_name() -> String {
    "OpenID Connect".to_owned()
}

fn default_scopes() -> Vec<String> {
    ["openid", "profile", "email", "groups"]
        .map(str::to_owned)
        .to_vec()
}

fn default_username_claim() -> String {
    "preferred_username".to_owned()
}

fn default_groups_claim() -> String {
    "groups".to_owned()
}

/// Every group that the configuration gives a meaning.
pub struct NamedGroups {
    pub admin: Option<String>,
    /// Only its members may sign in.
    pub allowed: Option<String>,
    pub share: Option<String>,
    /// Those that music folders name, some perhaps more than once.
    pub folders: Vec<String>,
}

impl NamedGroups {
    pub fn names(&self) -> BTreeSet<&str> {
        [&self.admin, &self.allowed, &self.share]
            .into_iter()
            .flatten()
            .chain(&self.folders)
            .map(String::as_str)
            .collect()
    }
}

impl Config {
    pub fn named_groups(&self) -> NamedGroups {
        let folders = self.music_folders.iter();
        NamedGroups {
            admin: self.oidc.admin_group.clone(),
            allowed: self.oidc.allowed_group.clone(),
            share: self.shares.allowed_group.clone(),
            folders: folders
                .filter_map(|folder| folder.groups.clone())
                .flatten()
                .collect(),
        }
    }

    /// Reads the file, applies the environment, reads the secret files and checks everything.
    pub fn load(
        path: &Path,
        env: impl Iterator<Item = (String, String)>,
    ) -> Result<Self, ConfigError> {
        let mut config: Self = deserialize(read_table(path, env)?)?;
        config.validate()?;
        config.oidc.client_secret =
            read_secret("oidc.client_secret_file", &config.oidc.client_secret_file)?;
        if let Some(scim) = &mut config.scim {
            scim.token = read_secret("scim.token_file", &scim.token_file)?;
            let token = scim.token.expose().trim_end_matches('=');
            if token.is_empty()
                || !token
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"-._~+/".contains(&byte))
            {
                return Err(invalid(
                    "scim.token_file",
                    "the file must contain one bearer token",
                ));
            }
        }
        Ok(config)
    }

    fn validate(&self) -> Result<(), ConfigError> {
        if self.music_folders.is_empty() {
            return Err(invalid("music_folder", "at least one is needed"));
        }
        let mut names = HashSet::new();
        for folder in &self.music_folders {
            if folder.name.trim().is_empty() {
                return Err(invalid("music_folder.name", "must not be empty"));
            }
            if !names.insert(&folder.name) {
                let problem = format!("`{}` is used twice", folder.name);
                return Err(invalid("music_folder.name", problem));
            }
            if folder.path.as_os_str().is_empty() {
                return Err(invalid("music_folder.path", "must not be empty"));
            }
            if let Some(groups) = &folder.groups {
                if groups.is_empty() {
                    let problem = "must name a group. Leave it out to let every user in";
                    return Err(invalid("music_folder.groups", problem));
                }
                if groups.iter().any(|group| group.trim().is_empty()) {
                    return Err(invalid(
                        "music_folder.groups",
                        "must not contain empty names",
                    ));
                }
            }
        }
        if self.scan.interval.is_zero() {
            return Err(invalid("scan.interval", "must be longer than zero"));
        }

        let oidc = &self.oidc;
        let texts = [
            ("oidc.client_id", Some(&oidc.client_id)),
            ("oidc.provider_name", Some(&oidc.provider_name)),
            ("oidc.username_claim", Some(&oidc.username_claim)),
            ("oidc.groups_claim", Some(&oidc.groups_claim)),
            ("oidc.admin_group", oidc.admin_group.as_ref()),
            ("oidc.allowed_group", oidc.allowed_group.as_ref()),
            ("shares.allowed_group", self.shares.allowed_group.as_ref()),
        ];
        for (setting, text) in texts {
            if text.is_some_and(|text| text.trim().is_empty()) {
                return Err(invalid(setting, "must not be empty"));
            }
        }
        if !oidc.scopes.iter().any(|scope| scope == "openid") {
            return Err(invalid("oidc.scopes", "must contain `openid`"));
        }
        if oidc.max_login_age.is_some_and(|age| age.is_zero()) {
            return Err(invalid("oidc.max_login_age", "must be longer than zero"));
        }

        let shares = &self.shares;
        if shares.default_expiry.is_zero() {
            return Err(invalid("shares.default_expiry", "must be longer than zero"));
        }
        if shares.max_expiry > LONGEST_EXPIRY {
            return Err(invalid("shares.max_expiry", "must be at most 365d"));
        }
        if shares.default_expiry > shares.max_expiry {
            let problem = "must not be longer than shares.max_expiry";
            return Err(invalid("shares.default_expiry", problem));
        }
        Ok(())
    }
}

/// Reads only the listen address, so the health check needs neither secrets nor a full setup.
pub fn load_listen(
    path: &Path,
    env: impl Iterator<Item = (String, String)>,
) -> Result<SocketAddr, ConfigError> {
    #[derive(Deserialize)]
    struct Listen {
        #[serde(default = "default_listen")]
        listen: SocketAddr,
    }
    deserialize::<Listen>(read_table(path, env)?).map(|config| config.listen)
}

/// Reads only the data folder, for a backup.
pub fn load_data_dir(
    path: &Path,
    env: impl Iterator<Item = (String, String)>,
) -> Result<PathBuf, ConfigError> {
    #[derive(Deserialize)]
    struct Data {
        #[serde(default = "default_data_dir")]
        data_dir: PathBuf,
    }
    deserialize::<Data>(read_table(path, env)?).map(|config| config.data_dir)
}

fn read_table(
    path: &Path,
    env: impl Iterator<Item = (String, String)>,
) -> Result<Table, ConfigError> {
    let text = fs::read_to_string(path).map_err(|error| {
        ConfigError(format!(
            "cannot read the configuration file {}: {}",
            path.display(),
            explain(&error, path, Access::Read)
        ))
    })?;
    let mut table: Table = text.parse().map_err(|error| {
        ConfigError(format!(
            "the configuration file {} is not valid TOML: {error}",
            path.display()
        ))
    })?;
    for (name, value) in env {
        apply_override(&mut table, &name, &value)?;
    }
    Ok(table)
}

fn apply_override(table: &mut Table, name: &str, text: &str) -> Result<(), ConfigError> {
    let Some(setting) = name.strip_prefix(ENV_PREFIX) else {
        return Ok(());
    };
    let setting = setting.replace("__", ".").to_lowercase();
    let Some((_, kind)) = OVERRIDES.iter().find(|(known, _)| *known == setting) else {
        // Not an error: container engines may add variables of their own for a service
        // with this name.
        tracing::warn!("ignoring the unknown environment variable {name}");
        return Ok(());
    };
    let value = match kind {
        Kind::Text => Value::String(text.to_owned()),
        Kind::List => text
            .split(',')
            .map(str::trim)
            .filter(|item| !item.is_empty())
            .map(|item| Value::String(item.to_owned()))
            .collect::<Vec<_>>()
            .into(),
        Kind::Integer => text
            .parse::<i64>()
            .map_err(|_| invalid(&setting, format!("{name} must be a whole number")))?
            .into(),
        Kind::Bool => text
            .parse::<bool>()
            .map_err(|_| invalid(&setting, format!("{name} must be true or false")))?
            .into(),
    };
    match setting.split_once('.') {
        None => {
            table.insert(setting, value);
        }
        Some((section, key)) => {
            table
                .entry(section)
                .or_insert_with(|| Value::Table(Table::new()))
                .as_table_mut()
                .ok_or_else(|| invalid(section, "must be a section"))?
                .insert(key.to_owned(), value);
        }
    }
    Ok(())
}

fn deserialize<T: DeserializeOwned>(table: Table) -> Result<T, ConfigError> {
    serde_path_to_error::deserialize(table).map_err(|error| {
        let setting = error.path().to_string();
        let problem = error.inner().message();
        // The path is `.` when the problem is at the top level.
        if setting == "." {
            ConfigError(format!("configuration: {problem}"))
        } else {
            invalid(&setting, problem)
        }
    })
}

fn read_secret(setting: &str, path: &Path) -> Result<Secret, ConfigError> {
    let text = fs::read_to_string(path).map_err(|error| {
        let problem = explain(&error, path, Access::Read);
        invalid(
            setting,
            format!("cannot read {}: {problem}", path.display()),
        )
    })?;
    let secret = text.trim_end_matches(['\r', '\n']);
    if secret.is_empty() {
        return Err(invalid(setting, format!("{} is empty", path.display())));
    }
    Ok(Secret(secret.to_owned()))
}

/// Accepts `https` URLs, and `http` only on this machine.
pub fn check_secure_url(text: &str) -> Result<Uri, String> {
    let uri: Uri = text
        .parse()
        .map_err(|_| format!("`{text}` is not a valid URL"))?;
    let host = uri.host().unwrap_or_default();
    let local = matches!(host, "localhost" | "127.0.0.1" | "[::1]");
    match uri.scheme_str() {
        Some("https") => Ok(uri),
        Some("http") if local => Ok(uri),
        Some("http") => Err("must use https, except on localhost".to_owned()),
        _ => Err(format!("`{text}` must start with https://")),
    }
}

/// Like `check_secure_url`, but without credentials, query or fragment.
fn check_url(text: &str) -> Result<Uri, String> {
    let uri = check_secure_url(text)?;
    let host = uri.host().unwrap_or_default();
    if host.is_empty() || uri.authority().is_some_and(|a| a.as_str().contains('@')) {
        return Err(format!("`{text}` is not a valid URL"));
    }
    if uri.query().is_some() || text.contains('#') {
        return Err("must not contain a query or fragment".to_owned());
    }
    Ok(uri)
}

fn origin<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let text = String::deserialize(deserializer)?;
    let uri = check_url(&text).map_err(D::Error::custom)?;
    if uri.path() != "/" {
        return Err(D::Error::custom("must not contain a path"));
    }
    // Browsers send the origin in lower case and without the default port, and it is compared with
    // this value.
    let origin = text.trim_end_matches('/').to_lowercase();
    let default_port = if origin.starts_with("https:") {
        ":443"
    } else {
        ":80"
    };
    Ok(origin
        .strip_suffix(default_port)
        .unwrap_or(&origin)
        .to_owned())
}

fn optional_origin<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    origin(deserializer).map(Some)
}

fn issuer<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let text = String::deserialize(deserializer)?;
    check_url(&text).map_err(D::Error::custom)?;
    Ok(text)
}

fn duration<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Duration, D::Error> {
    let text = String::deserialize(deserializer)?;
    let units = [("s", 1), ("m", 60), ("h", 60 * 60), ("d", 24 * 60 * 60)];
    parse_quantity(&text, &units)
        .map(Duration::from_secs)
        .ok_or_else(|| D::Error::custom(format!("`{text}` is not a duration such as 30m or 24h")))
}

fn optional_duration<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Duration>, D::Error> {
    duration(deserializer).map(Some)
}

fn size<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
    let text = String::deserialize(deserializer)?;
    let units = [
        ("KB", 1_000),
        ("MB", 1_000_000),
        ("GB", 1_000_000_000),
        ("TB", 1_000_000_000_000),
    ];
    parse_quantity(&text, &units)
        .ok_or_else(|| D::Error::custom(format!("`{text}` is not a size such as 500MB or 2GB")))
}

/// Parses a whole number followed by one of the units.
fn parse_quantity(text: &str, units: &[(&str, u64)]) -> Option<u64> {
    units.iter().find_map(|(unit, factor)| {
        let number: u64 = text.strip_suffix(unit)?.trim_end().parse().ok()?;
        number.checked_mul(*factor)
    })
}

impl<'de> Deserialize<'de> for Network {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        parse_network(&text).ok_or_else(|| {
            D::Error::custom(format!(
                "`{text}` is not an IP address or a range such as 10.0.0.0/8"
            ))
        })
    }
}

fn parse_network(text: &str) -> Option<Network> {
    let (address, prefix) = match text.split_once('/') {
        Some((address, prefix)) => (address, Some(prefix)),
        None => (text, None),
    };
    let address: IpAddr = address.parse().ok()?;
    let longest = if address.is_ipv4() { 32 } else { 128 };
    let prefix = match prefix {
        Some(prefix) => prefix.parse().ok()?,
        None => longest,
    };
    (prefix <= longest).then_some(Network { address, prefix })
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE: &str = include_str!("../config.example.toml");

    #[test]
    fn networks_contain_their_addresses() {
        let contains = |network: &str, address: &str| {
            parse_network(network)
                .unwrap()
                .contains(address.parse().unwrap())
        };
        assert!(contains("10.0.0.0/8", "10.255.0.1"));
        assert!(!contains("10.0.0.0/8", "11.0.0.1"));
        assert!(contains("10.0.0.0/8", "::ffff:10.1.2.3"));
        assert!(contains("192.168.1.5", "192.168.1.5"));
        assert!(!contains("192.168.1.5", "192.168.1.4"));
        assert!(contains("0.0.0.0/0", "8.8.8.8"));
        assert!(!contains("0.0.0.0/0", "::1"));
        assert!(contains("172.16.0.0/12", "172.31.255.255"));
        assert!(!contains("172.16.0.0/12", "172.32.0.0"));
        assert!(contains("fd00::/8", "fd12::1"));
        assert!(!contains("fd00::/8", "fe00::1"));
        assert!(contains("::/0", "2001:db8::1"));
        assert!(contains("::/0", "10.0.0.1"));
        assert!(contains("::1", "::1"));
        assert!(!contains("::1", "::2"));
        assert!(contains("::ffff:10.0.0.0/104", "10.9.9.9"));
        assert!(!contains("::ffff:10.0.0.0/104", "11.9.9.9"));
    }

    /// Loads a configuration with a real secret file in place of the one it names.
    fn load(text: &str, env: &[(&str, &str)]) -> Result<Config, String> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let secret = dir.path().join("secret");
        fs::write(&path, text).unwrap();
        fs::write(&secret, "s3cret\n").unwrap();
        let secret_file = (
            "RUSTONIC_OIDC__CLIENT_SECRET_FILE",
            secret.to_str().unwrap(),
        );
        let env = std::iter::once(&secret_file)
            .chain(env)
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()));
        Config::load(&path, env).map_err(|error| error.to_string())
    }

    #[track_caller]
    fn assert_error(result: Result<Config, String>, expected: &[&str]) {
        let error = result.err().expect("the configuration should be refused");
        for part in expected {
            assert!(error.contains(part), "`{part}` is missing from: {error}");
        }
    }

    #[test]
    fn example_is_valid() {
        let config = load(EXAMPLE, &[]).ok().unwrap();
        assert_eq!(config.public_url, "https://music.example.com");
        assert_eq!(config.oidc.client_secret.expose(), "s3cret");
        assert_eq!(config.scan.interval, Duration::from_secs(86_400));
        assert_eq!(config.transcoding.cache_size, 500_000_000);
        assert!(config.scim.is_none());
        assert_eq!(config.shares.access, ShareAccess::Off);
        assert_eq!(config.shares.default_expiry, Duration::from_secs(604_800));
        assert_eq!(config.shares.max_expiry, Duration::from_secs(2_592_000));
        assert!(!config.online.enabled);
        assert_eq!(config.online.cache_size, 200_000_000);
        assert_eq!(config.oidc.max_login_age, None);
    }

    #[test]
    fn missing_settings_are_named() {
        for (line, name) in [
            ("public_url = \"https://music.example.com\"", "public_url"),
            ("issuer = \"https://id.example.com\"", "issuer"),
            ("client_id = \"rustonic\"", "client_id"),
            ("path = \"/music\"", "path"),
        ] {
            assert!(EXAMPLE.contains(line));
            assert_error(load(&EXAMPLE.replace(line, ""), &[]), &["missing", name]);
        }
        let folder = "[[music_folder]]\nname = \"Music\"\npath = \"/music\"";
        let example = EXAMPLE.replace("\r\n", "\n");
        assert!(example.contains(folder));
        assert_error(
            load(&example.replace(folder, ""), &[]),
            &["missing", "music_folder"],
        );
    }

    #[test]
    fn folder_groups_must_have_names() {
        let with = |groups: &str| {
            let line = "path = \"/music\"";
            load(&EXAMPLE.replace(line, &format!("{line}\n{groups}")), &[])
        };
        let groups = |config: Config| config.music_folders[0].groups.clone();
        assert_eq!(groups(with("").ok().unwrap()), None);
        let family = with("groups = [\"family\"]").ok().unwrap();
        assert_eq!(groups(family), Some(vec!["family".to_owned()]));
        assert_error(with("groups = []"), &["music_folder.groups"]);
        assert_error(with("groups = [\"a\", \" \"]"), &["music_folder.groups"]);
    }

    #[test]
    fn invalid_settings_are_named() {
        for (name, value, setting) in [
            ("PUBLIC_URL", "music.example.com", "public_url"),
            ("PUBLIC_URL", "http://music.example.com", "public_url"),
            ("PUBLIC_URL", "https://example.com/music", "public_url"),
            ("LISTEN", "4533", "listen"),
            ("TRUSTED_PROXIES", "10.0.0.0/33", "trusted_proxies"),
            ("SCAN__WATCH", "yes", "scan.watch"),
            ("SCAN__INTERVAL", "0h", "scan.interval"),
            ("SCAN__INTERVAL", "soon", "scan.interval"),
            ("OIDC__ISSUER", "http://id.example.com", "oidc.issuer"),
            ("OIDC__SCOPES", "profile", "oidc.scopes"),
            ("OIDC__ADMIN_GROUP", "", "oidc.admin_group"),
            ("OIDC__MAX_LOGIN_AGE", "90", "oidc.max_login_age"),
            ("OIDC__CLIENT_SECRET_FILE", "/nope", "oidc.client_secret"),
            ("SCIM__TOKEN_FILE", "/nope", "scim.token_file"),
            ("TRANSCODING__MAX_JOBS", "0", "transcoding.max_jobs"),
            ("TRANSCODING__CACHE_SIZE", "99999999999TB", "cache_size"),
            ("SHARES__ACCESS", "everyone", "shares.access"),
            ("SHARES__ALLOWED_GROUP", " ", "shares.allowed_group"),
            ("SHARES__DEFAULT_EXPIRY", "0d", "shares.default_expiry"),
            ("SHARES__DEFAULT_EXPIRY", "31d", "shares.default_expiry"),
            ("SHARES__MAX_EXPIRY", "366d", "shares.max_expiry"),
            ("ONLINE__ENABLED", "yes", "online.enabled"),
            ("ONLINE__CACHE_SIZE", "200", "online.cache_size"),
        ] {
            let name = format!("{ENV_PREFIX}{name}");
            assert_error(load(EXAMPLE, &[(&name, value)]), &[setting]);
        }
        assert_error(
            load(&EXAMPLE.replace("watch =", "wach ="), &[]),
            &["scan", "wach"],
        );
    }

    #[test]
    fn sharing_needs_the_setting_and_the_group() {
        let allows = |access, group: Option<&str>, user: Option<&str>| {
            let shares = Shares {
                access,
                allowed_group: group.map(str::to_owned),
                ..Shares::default()
            };
            shares.allows(user)
        };
        for access in [ShareAccess::SignedIn, ShareAccess::Public] {
            assert!(allows(access, None, None));
            assert!(allows(access, None, Some("old")));
            assert!(allows(access, Some("new"), Some("new")));
            assert!(!allows(access, Some("new"), Some("old")));
            assert!(!allows(access, Some("new"), None));
        }
        assert!(!allows(ShareAccess::Off, None, None));
        assert!(!allows(ShareAccess::Off, Some("new"), Some("new")));
    }

    #[test]
    fn public_url_becomes_an_origin() {
        for (written, origin) in [
            (
                "https://Music.Example.com:443/",
                "https://music.example.com",
            ),
            ("http://localhost:80", "http://localhost"),
            ("https://a.example:80", "https://a.example:80"),
            ("https://a.example:8443", "https://a.example:8443"),
        ] {
            let config = load(EXAMPLE, &[("RUSTONIC_PUBLIC_URL", written)]);
            assert_eq!(config.ok().unwrap().public_url, origin);
        }
    }

    #[test]
    fn environment_overrides_the_file() {
        let env = [
            ("RUSTONIC_PUBLIC_URL", "http://localhost:4533/"),
            ("RUSTONIC_TRUSTED_PROXIES", "10.1.0.0/16, ::1"),
            ("RUSTONIC_OIDC__ISSUER", "https://id.example.com/app/"),
            ("RUSTONIC_TRANSCODING__MAX_JOBS", "5"),
            ("RUSTONIC_PORT", "tcp://10.0.0.1:4533"),
            ("UNRELATED", "x"),
        ];
        let config = load(EXAMPLE, &env).ok().unwrap();
        assert_eq!(config.public_url, "http://localhost:4533");
        assert_eq!(config.oidc.issuer, "https://id.example.com/app/");
        assert_eq!(config.transcoding.max_jobs.get(), 5);
        let ranges: Vec<_> = config
            .trusted_proxies
            .iter()
            .map(|network| format!("{}/{}", network.address, network.prefix))
            .collect();
        assert_eq!(ranges, ["10.1.0.0/16", "::1/128"]);
    }
}
