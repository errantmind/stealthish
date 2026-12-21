//! The native runtime reads the existing installation's configuration before changing it.
use crate::data::*;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub schema_version: u8,
    pub release: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data_dir: Option<PathBuf>,
    pub action_timeout: f64,
    pub navigation_timeout: f64,
    pub text_limit: usize,
    pub tab_limit: usize,
    pub rendering: String,
    pub search_engine: String,
    pub headless: bool,
    pub tab_policy: String,
    // One encounter keeps these limits across all tool calls and challenge rounds.
    pub verification_actions: u32,
    pub verification_timeout: f64,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            schema_version: 1,
            release: String::new(),
            data_dir: None,
            action_timeout: 120.0,
            navigation_timeout: 60.0,
            text_limit: 16000,
            tab_limit: 20,
            rendering: "native".into(),
            search_engine: "kagi".into(),
            headless: true,
            tab_policy: "strict".into(),
            verification_actions: 40,
            verification_timeout: 300.0,
        }
    }
}
impl Config {
    pub fn action_timeout_ms(&self) -> u64 {
        (self.action_timeout * 1000.0).ceil() as u64
    }
    pub fn navigation_timeout_ms(&self) -> u64 {
        (self.navigation_timeout * 1000.0).ceil() as u64
    }
    pub fn load(root: &Path) -> Result<Self> {
        let raw = read_small(&root.join("config.toml"), 32768)?;
        let config: Self =
            toml::from_str(str::from_utf8(&raw).map_err(|_| Fault("INVALID_CONFIG"))?)
                .map_err(|_| Fault("INVALID_CONFIG"))?;
        release_id(&config.release)?;
        if config.schema_version != 1
            || config
                .data_dir
                .as_ref()
                .is_some_and(|p| canonicalize(p).as_deref().ok() != Some(root))
            || !(1..=20).contains(&config.tab_limit)
            || !(1..=100000).contains(&config.text_limit)
            || !matches!(config.tab_policy.as_str(), "strict" | "lru")
            || !matches!(
                config.search_engine.as_str(),
                "kagi" | "bing" | "google" | "yahoo" | "brave" | "duckduckgo"
            )
        {
            return Err(Fault("INVALID_CONFIG"));
        }
        if !(1..=200).contains(&config.verification_actions) {
            return Err(Fault("INVALID_CONFIG"));
        }
        for seconds in [
            config.navigation_timeout,
            config.action_timeout,
            config.verification_timeout,
        ] {
            if !seconds.is_finite() || seconds <= 0.0 || seconds > 600.0 {
                return Err(Fault("INVALID_CONFIG"));
            }
        }
        Ok(config)
    }
}
