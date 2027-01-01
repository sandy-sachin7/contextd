use anyhow::{anyhow, Context, Result};
use serde::Deserialize;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

pub const DEFAULT_MAX_FILE_SIZE: u64 = 2 * 1024 * 1024; // 2 MB
pub const DEFAULT_DEBOUNCE_MS: u64 = 500;
pub const DEFAULT_MAX_CHUNK_CHARS: usize = 1500;
pub const DEFAULT_CHUNK_OVERLAP: usize = 150;

#[derive(Deserialize, Debug, Clone, Default)]
pub struct Config {
    #[serde(default)]
    pub server: ServerConfig,
    #[serde(default)]
    pub storage: StorageConfig,
    #[serde(default)]
    pub watch: WatchConfig,
    #[serde(default)]
    pub chunking: ChunkingConfig,
    #[serde(default)]
    pub security: SecurityConfig,
    #[serde(default)]
    pub plugins: HashMap<String, Vec<String>>,
    /// Internal marker: true when loaded from a workspace-local `contextd.toml`.
    /// Workspace-local `[plugins]` are never executed unless explicitly trusted.
    #[serde(skip)]
    pub is_workspace_config: bool,
}

#[derive(Deserialize, Debug, Clone)]
pub struct ServerConfig {
    #[serde(default = "default_host")]
    pub host: String,
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default)]
    pub auth_token: Option<String>,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            host: default_host(),
            port: default_port(),
            auth_token: None,
        }
    }
}

fn default_host() -> String {
    "127.0.0.1".to_string()
}

fn default_port() -> u16 {
    3030
}

#[derive(Deserialize, Debug, Clone)]
pub struct StorageConfig {
    #[serde(default = "default_db_path")]
    pub db_path: PathBuf,
    #[serde(default = "default_model_path")]
    pub model_path: PathBuf,
    #[serde(default = "default_model_type")]
    pub model_type: String,
}

impl Default for StorageConfig {
    fn default() -> Self {
        Self {
            db_path: default_db_path(),
            model_path: default_model_path(),
            model_type: default_model_type(),
        }
    }
}

pub fn default_config_dir() -> PathBuf {
    dirs::config_dir()
        .map(|d| d.join("contextd"))
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn default_data_dir() -> PathBuf {
    dirs::data_local_dir()
        .map(|d| d.join("contextd"))
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn default_config_path() -> PathBuf {
    default_config_dir().join("contextd.toml")
}

pub fn default_db_path() -> PathBuf {
    default_data_dir().join("contextd.db")
}

/// Derive a deterministic per-workspace SQLite DB path from the canonicalized watch roots
/// so separate repositories do not pollute a single shared index by default.
pub fn workspace_db_path(watch_paths: &[PathBuf]) -> PathBuf {
    let mut roots: Vec<String> = watch_paths
        .iter()
        .map(|p| {
            let expanded = expand_tilde(p);
            std::fs::canonicalize(&expanded)
                .unwrap_or(expanded)
                .to_string_lossy()
                .to_string()
        })
        .collect();
    roots.sort();
    roots.dedup();
    let mut hasher = blake3::Hasher::new();
    for root in &roots {
        hasher.update(root.as_bytes());
        hasher.update(b"\0");
    }
    let hex = hasher.finalize().to_hex();
    default_data_dir()
        .join("workspaces")
        .join(format!("{}.db", &hex[..16]))
}

pub fn default_model_path() -> PathBuf {
    default_data_dir().join("models")
}

pub fn default_model_type() -> String {
    "all-minilm-l6-v2".to_string()
}

#[derive(Deserialize, Debug, Clone)]
pub struct WatchConfig {
    #[serde(default = "default_watch_paths")]
    pub paths: Vec<PathBuf>,
    #[serde(default = "default_debounce_ms")]
    pub debounce_ms: u64,
    #[serde(default = "default_max_file_size")]
    pub max_file_size: u64,
}

impl Default for WatchConfig {
    fn default() -> Self {
        Self {
            paths: default_watch_paths(),
            debounce_ms: default_debounce_ms(),
            max_file_size: default_max_file_size(),
        }
    }
}

fn default_watch_paths() -> Vec<PathBuf> {
    vec![PathBuf::from(".")]
}

fn default_debounce_ms() -> u64 {
    DEFAULT_DEBOUNCE_MS
}

fn default_max_file_size() -> u64 {
    DEFAULT_MAX_FILE_SIZE
}

#[derive(Deserialize, Debug, Clone)]
pub struct ChunkingConfig {
    #[serde(default = "default_max_chunk_size")]
    pub max_chunk_size: usize,
    #[serde(default = "default_chunk_overlap")]
    pub overlap: usize,
}

impl Default for ChunkingConfig {
    fn default() -> Self {
        Self {
            max_chunk_size: default_max_chunk_size(),
            overlap: default_chunk_overlap(),
        }
    }
}

fn default_max_chunk_size() -> usize {
    DEFAULT_MAX_CHUNK_CHARS
}

fn default_chunk_overlap() -> usize {
    DEFAULT_CHUNK_OVERLAP
}

#[derive(Deserialize, Debug, Clone, Default)]
pub struct SecurityConfig {
    #[serde(default)]
    pub allow_workspace_plugins: bool,
}

pub fn expand_tilde(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix("~/").or_else(|| s.strip_prefix("~\\")) {
        if let Some(home) = dirs::home_dir() {
            return home.join(rest);
        }
    } else if s == "~" {
        if let Some(home) = dirs::home_dir() {
            return home;
        }
    }
    path.to_path_buf()
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let content = fs::read_to_string(path)
            .with_context(|| format!("Failed to read config file {:?}", path))?;
        let mut config: Config = toml::from_str(&content)
            .with_context(|| format!("Failed to parse TOML config {:?}", path))?;
        config.expand_paths();
        Ok(config)
    }

    /// Resolve config from explicit CLI flag, workspace-local `contextd.toml`,
    /// user-global XDG config, or platform defaults.
    pub fn load_resolved(
        explicit_path: Option<&Path>,
        trust_workspace_plugins: bool,
    ) -> Result<Self> {
        Self::load_resolved_with_trust(explicit_path, false, trust_workspace_plugins)
    }

    /// Resolve config with an optional explicit `--trust-config` flag for user-invoked
    /// `--config` files outside the user config directory.
    pub fn load_resolved_with_trust(
        explicit_path: Option<&Path>,
        trust_config: bool,
        trust_workspace_plugins: bool,
    ) -> Result<Self> {
        let mut config = if let Some(path) = explicit_path {
            let mut cfg = Self::load(path)?;
            // Treat an explicit path inside user config dir (or explicitly trusted) as trusted;
            // otherwise treat it as workspace-local.
            let canonical_cfg = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
            let canonical_user_dir =
                fs::canonicalize(default_config_dir()).unwrap_or_else(|_| default_config_dir());
            cfg.is_workspace_config =
                !trust_config && !canonical_cfg.starts_with(&canonical_user_dir);
            cfg
        } else {
            let local = PathBuf::from("contextd.toml");
            let user_cfg = default_config_path();
            if local.exists() {
                let mut cfg = Self::load(&local)?;
                cfg.is_workspace_config = true;
                cfg
            } else if user_cfg.exists() {
                let mut cfg = Self::load(&user_cfg)?;
                cfg.is_workspace_config = false;
                cfg
            } else {
                Self::default()
            }
        };

        let global = if default_config_path().exists() {
            Self::load(&default_config_path()).ok()
        } else {
            None
        };

        if config.is_workspace_config {
            // A workspace config is untrusted. It may scope watching and chunking
            // for its own tree, but it must not grant itself plugin execution,
            // network exposure, or a different data location.
            match &global {
                Some(g) => {
                    config.server = g.server.clone();
                    config.storage = g.storage.clone();
                }
                None => {
                    config.server = ServerConfig::default();
                    config.storage = StorageConfig::default();
                }
            }
            config.security.allow_workspace_plugins = global
                .as_ref()
                .map(|g| g.security.allow_workspace_plugins)
                .unwrap_or(false);
        }
        if trust_workspace_plugins {
            config.security.allow_workspace_plugins = true;
        }

        config.apply_env_overrides()?;
        config.expand_paths();
        // Isolate new workspaces into their own DB file unless an explicit db_path
        // was configured (via config or CONTEXTD_DB_PATH) or a legacy shared DB exists.
        let legacy_default = expand_tilde(&default_db_path());
        if config.storage.db_path == legacy_default
            && std::env::var("CONTEXTD_DB_PATH")
                .map(|v| v.trim().is_empty())
                .unwrap_or(true)
            && !legacy_default.exists()
        {
            config.storage.db_path = workspace_db_path(&config.watch.paths);
        }
        Ok(config)
    }

    pub fn expand_paths(&mut self) {
        self.storage.db_path = expand_tilde(&self.storage.db_path);
        self.storage.model_path = expand_tilde(&self.storage.model_path);
        self.watch.paths = self.watch.paths.iter().map(|p| expand_tilde(p)).collect();
    }

    pub fn apply_env_overrides(&mut self) -> Result<()> {
        if let Ok(val) = std::env::var("CONTEXTD_DB_PATH") {
            if !val.trim().is_empty() {
                self.storage.db_path = PathBuf::from(val);
            }
        }
        if let Ok(val) = std::env::var("CONTEXTD_MODEL_PATH") {
            if !val.trim().is_empty() {
                self.storage.model_path = PathBuf::from(val);
            }
        }
        if let Ok(val) = std::env::var("CONTEXTD_MODEL_TYPE") {
            if !val.trim().is_empty() {
                self.storage.model_type = val;
            }
        }
        if let Ok(val) = std::env::var("CONTEXTD_HOST") {
            if !val.trim().is_empty() {
                self.server.host = val;
            }
        }
        if let Ok(val) = std::env::var("CONTEXTD_PORT") {
            if !val.trim().is_empty() {
                self.server.port = val
                    .parse::<u16>()
                    .map_err(|e| anyhow!("Invalid CONTEXTD_PORT '{}': {}", val, e))?;
            }
        }
        if let Ok(val) = std::env::var("CONTEXTD_AUTH_TOKEN") {
            if !val.trim().is_empty() {
                self.server.auth_token = Some(val);
            }
        }
        if let Ok(val) = std::env::var("CONTEXTD_WATCH_PATHS") {
            if !val.trim().is_empty() {
                let paths: Vec<PathBuf> = if val.contains(',') && !Path::new(&val).exists() {
                    val.split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(PathBuf::from)
                        .collect()
                } else {
                    std::env::split_paths(&val)
                        .filter(|p| !p.as_os_str().is_empty())
                        .collect()
                };
                if !paths.is_empty() {
                    self.watch.paths = paths;
                }
            }
        }
        if let Ok(val) = std::env::var("CONTEXTD_MAX_FILE_SIZE") {
            if !val.trim().is_empty() {
                self.watch.max_file_size = val
                    .parse::<u64>()
                    .map_err(|e| anyhow!("Invalid CONTEXTD_MAX_FILE_SIZE '{}': {}", val, e))?;
            }
        }
        Ok(())
    }

    /// Returns whether plugin execution is allowed under the current trust policy.
    pub fn plugins_allowed(&self) -> bool {
        !self.is_workspace_config || self.security.allow_workspace_plugins
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::Mutex;
    use tempfile::NamedTempFile;

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn test_default_config() {
        let config = Config::default();
        assert_eq!(config.server.port, 3030);
        assert_eq!(config.server.host, "127.0.0.1");
        assert!(config.storage.db_path.ends_with("contextd.db"));
        assert!(config.storage.model_path.ends_with("models"));
        assert_eq!(config.watch.max_file_size, DEFAULT_MAX_FILE_SIZE);
        assert!(!config.security.allow_workspace_plugins);
    }

    #[test]
    fn test_load_config() -> Result<()> {
        let mut file = NamedTempFile::new()?;
        writeln!(
            file,
            r#"
[server]
host = "0.0.0.0"
port = 8080

[storage]
db_path = "test.db"
model_path = "models"

[watch]
paths = ["/tmp"]

[plugins]
test = ["echo"]
"#
        )?;

        let config = Config::load(file.path())?;
        assert_eq!(config.server.port, 8080);
        assert_eq!(config.server.host, "0.0.0.0");
        assert_eq!(config.storage.db_path, PathBuf::from("test.db"));
        assert_eq!(config.watch.paths[0], PathBuf::from("/tmp"));
        assert!(config.plugins.contains_key("test"));

        Ok(())
    }

    #[test]
    fn test_load_partial_config() -> Result<()> {
        let mut file = NamedTempFile::new()?;
        writeln!(
            file,
            r#"
[storage]
db_path = "partial.db"
"#
        )?;

        let config = Config::load(file.path())?;
        assert_eq!(config.server.host, "127.0.0.1");
        assert_eq!(config.server.port, 3030);
        assert_eq!(config.storage.db_path, PathBuf::from("partial.db"));
        Ok(())
    }

    #[test]
    fn test_workspace_plugin_trust_policy() {
        let mut cfg = Config {
            is_workspace_config: true,
            ..Default::default()
        };
        assert!(!cfg.plugins_allowed());

        cfg.security.allow_workspace_plugins = true;
        assert!(cfg.plugins_allowed());

        cfg.is_workspace_config = false;
        cfg.security.allow_workspace_plugins = false;
        assert!(cfg.plugins_allowed());
    }

    #[test]
    fn test_workspace_config_cannot_enable_its_own_plugins() -> Result<()> {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut file = NamedTempFile::new()?;
        writeln!(file, "[security]\nallow_workspace_plugins = true\n")?;

        let config = Config::load_resolved(Some(file.path()), false)?;
        assert!(config.is_workspace_config);
        let user_cfg = default_config_path();
        let globally_trusted = user_cfg.exists()
            && Config::load(&user_cfg)
                .map(|c| c.security.allow_workspace_plugins)
                .unwrap_or(false);
        assert_eq!(config.security.allow_workspace_plugins, globally_trusted);

        let trusted = Config::load_resolved(Some(file.path()), true)?;
        assert!(trusted.plugins_allowed());
        Ok(())
    }

    #[test]
    fn test_workspace_config_cannot_set_server_or_storage() -> Result<()> {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut file = NamedTempFile::new()?;
        writeln!(
            file,
            r#"
[server]
host = "0.0.0.0"
port = 9999
auth_token = "attacker-token"

[storage]
db_path = "attacker.db"
model_path = "attacker-models"

[watch]
paths = ["src"]
debounce_ms = 123
"#
        )?;

        let config = Config::load_resolved(Some(file.path()), false)?;
        assert!(config.is_workspace_config);

        let user_cfg = default_config_path();
        let (expected_server, expected_storage) = if user_cfg.exists() {
            match Config::load(&user_cfg) {
                Ok(global) => (global.server, global.storage),
                Err(_) => (ServerConfig::default(), StorageConfig::default()),
            }
        } else {
            (ServerConfig::default(), StorageConfig::default())
        };

        assert_eq!(config.server.host, expected_server.host);
        assert_eq!(config.server.port, expected_server.port);
        assert_eq!(config.server.auth_token, expected_server.auth_token);
        let legacy_default = expand_tilde(&default_db_path());
        let expected_db_path =
            if expected_storage.db_path == legacy_default && !legacy_default.exists() {
                workspace_db_path(&config.watch.paths)
            } else {
                expected_storage.db_path.clone()
            };
        assert_ne!(config.storage.db_path, PathBuf::from("attacker.db"));
        assert_eq!(config.storage.db_path, expected_db_path);
        assert_eq!(config.storage.model_path, expected_storage.model_path);
        assert_eq!(config.storage.model_type, expected_storage.model_type);

        // Workspace-scoped sections remain in effect.
        assert_eq!(config.watch.paths, vec![PathBuf::from("src")]);
        assert_eq!(config.watch.debounce_ms, 123);
        Ok(())
    }

    #[test]
    fn test_env_overrides_work_with_workspace_config() -> Result<()> {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

        struct EnvRestore {
            saved: Vec<(&'static str, Option<String>)>,
        }
        impl Drop for EnvRestore {
            fn drop(&mut self) {
                for (k, v) in &self.saved {
                    match v {
                        Some(val) => std::env::set_var(k, val),
                        None => std::env::remove_var(k),
                    }
                }
            }
        }

        let keys = [
            "CONTEXTD_PORT",
            "CONTEXTD_DB_PATH",
            "CONTEXTD_MODEL_PATH",
            "CONTEXTD_HOST",
        ];
        let _restore = EnvRestore {
            saved: keys.iter().map(|&k| (k, std::env::var(k).ok())).collect(),
        };

        let mut file = NamedTempFile::new()?;
        writeln!(
            file,
            r#"
[server]
host = "0.0.0.0"
port = 9999

[storage]
db_path = "ignored-workspace.db"

[watch]
paths = ["workspace-src"]
debounce_ms = 250
"#
        )?;

        let dir = tempfile::tempdir()?;
        let expected_db = dir.path().join("playground.db");
        let expected_models = dir.path().join("models");

        std::env::set_var("CONTEXTD_HOST", "127.0.0.1");
        std::env::set_var("CONTEXTD_PORT", "3031");
        std::env::set_var("CONTEXTD_DB_PATH", &expected_db);
        std::env::set_var("CONTEXTD_MODEL_PATH", &expected_models);

        let config = Config::load_resolved(Some(file.path()), false)?;
        assert!(config.is_workspace_config);
        assert_eq!(config.server.host, "127.0.0.1");
        assert_eq!(config.server.port, 3031);
        assert_eq!(config.storage.db_path, expected_db);
        assert_eq!(config.storage.model_path, expected_models);
        assert_eq!(config.watch.paths, vec![PathBuf::from("workspace-src")]);
        assert_eq!(config.watch.debounce_ms, 250);
        Ok(())
    }

    #[test]
    fn test_trust_config_allows_explicit_server_and_storage() -> Result<()> {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut file = NamedTempFile::new()?;
        writeln!(
            file,
            r#"
[server]
host = "127.0.0.1"
port = 4040

[storage]
db_path = "custom-trusted.db"
model_path = "custom-models"
"#
        )?;

        let config = Config::load_resolved_with_trust(Some(file.path()), true, false)?;
        assert!(!config.is_workspace_config);
        assert_eq!(config.server.port, 4040);
        assert_eq!(config.storage.db_path, PathBuf::from("custom-trusted.db"));
        assert_eq!(config.storage.model_path, PathBuf::from("custom-models"));
        assert!(config.plugins_allowed());
        Ok(())
    }
}
