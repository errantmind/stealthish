//! Verify the official Chrome Web Store installation. Never write Chrome policy.
use crate::data::*;
use playwright_rs::{BrowserContext, Page};
use serde_json::{Value, json};
use std::time::Duration;

const RULESETS: [&str; 6] = [
    "ublock-filters",
    "easylist",
    "easyprivacy",
    "pgl",
    "ublock-badware",
    "urlhaus-full",
];
const REGISTRATION: &str = r#"id => {
    const record = JSON.parse(document.body.innerText).find(entry => entry.id === id);
    if (!record) return null;
    return {status: record.registry_status, reasons: record.disable_reasons,
        store: record.creation_flags.includes('FROM_WEBSTORE'), version: record.version,
        all: record.permissions?.active?.explicit_hosts?.includes('<all_urls>')};
}"#;
const DASHBOARD: &str = "chrome-extension://ddkjiahejlhfcafbddmgiahcphecmpfh/dashboard.html";

/// Chrome reads the same Store entry from different directories on Linux and Mac.
#[cfg(unix)]
pub fn register(directory: &std::path::Path) -> Result<()> {
    private_dir(directory)?;
    let file = std::fs::File::create_new(directory.join(format!("{STORE_ID}.json")))?;
    serde_json::to_writer(file, &json!({"external_update_url": STORE_URL}))?;
    Ok(())
}

async fn internal(page: &Page, url: &str) -> Result<()> {
    page.goto(url, None)
        .await
        .map_err(|_| Fault("BLOCKER_SETTINGS_UNAVAILABLE"))?;
    if page.url() != url {
        return Err(Fault("BLOCKER_SETTINGS_UNAVAILABLE"));
    }
    Ok(())
}

/// True only if Chrome's resolved policy provisions the approved Store package.
pub async fn policy(page: &Page) -> Result<bool> {
    internal(page, "chrome://policy/").await?;
    for _ in 0..80 {
        let policy: Value = page
            .evaluate(include_str!("pages/store-policy.js"), Some(&STORE_ID))
            .await
            .map_err(|_| Fault("BLOCKER_POLICY_UNAVAILABLE"))?;
        if policy.is_null() {
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        }
        let mode = policy["mode"].as_str();
        let source = policy["source"].as_str();
        if source.is_some_and(|value| value != STORE_URL) {
            return Err(Fault("BLOCKER_POLICY_SOURCE"));
        }
        if matches!(mode, Some("force_installed" | "normal_installed")) {
            return if source == Some(STORE_URL) {
                Ok(true)
            } else {
                Err(Fault("BLOCKER_POLICY_SOURCE"))
            };
        }
        if mode == Some("allowed") {
            return Ok(false);
        }
        let blocked = policy["block"]
            .as_array()
            .ok_or(Fault("BLOCKER_POLICY_UNAVAILABLE"))?;
        if matches!(mode, Some("blocked" | "removed")) || blocked.iter().any(|id| id == STORE_ID) {
            return Err(Fault("BLOCKER_POLICY_DENIED"));
        }
        if mode.is_some() {
            return Err(Fault("BLOCKER_POLICY_UNAVAILABLE"));
        }
        if let Some(value) = policy["forced"].as_str() {
            let (id, source) = value.split_once(';').unwrap_or((value, STORE_URL));
            return if id == STORE_ID && source == STORE_URL {
                Ok(true)
            } else {
                Err(Fault("BLOCKER_POLICY_SOURCE"))
            };
        }
        if matches!(policy["base"].as_str(), Some("blocked" | "removed"))
            || (policy["allow"] != true && blocked.iter().any(|id| id == "*"))
        {
            return Err(Fault("BLOCKER_POLICY_DENIED"));
        }
        return Ok(false);
    }
    Err(Fault("BLOCKER_POLICY_UNAVAILABLE"))
}

/// A missing registration and an unreadable registration are different: only
/// proven absence in a new profile can authorize first-run initialization.
pub async fn registration(page: &Page, wait: bool) -> Result<Option<Value>> {
    for attempt in 0..if wait { 40 } else { 1 } {
        if attempt != 0 {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        internal(page, "chrome://extensions-internals/").await?;
        let record: Option<Value> = page
            .evaluate(REGISTRATION, Some(&STORE_ID))
            .await
            .map_err(|_| Fault("BLOCKER_SETTINGS_UNAVAILABLE"))?;
        if let Some(value) = record {
            if value["store"] != true {
                return Err(Fault("BLOCKER_POLICY_SOURCE"));
            }
            return Ok(Some(value));
        }
    }
    Ok(None)
}

pub async fn verify(
    context: &BrowserContext,
    page: &Page,
    initialize: bool,
    maintenance: bool,
    initial_store: bool,
) -> Result<Value> {
    let mut record = registration(page, maintenance)
        .await?
        .ok_or(Fault("BLOCKER_NOT_INSTALLED"))?;
    if cfg!(any(windows, target_os = "macos"))
        && initial_store
        && record["status"] == "DISABLED"
        && record["reasons"] == json!(["DISABLE_EXTERNAL_EXTENSION"])
    {
        // This ID was absent in a new profile before installation. Respect every
        // other disable reason, including the user's and the administrator's.
        internal(page, "chrome://extensions/").await?;
        let enabled: bool = page.evaluate(r#"async id => {
            if (location.href !== 'chrome://extensions/') return false;
            return await new Promise(resolve => chrome.management.setEnabled(id, true, () => resolve(!chrome.runtime.lastError)));
        }"#, Some(&STORE_ID)).await.map_err(|_| Fault("BLOCKER_DISABLED"))?;
        if !enabled {
            return Err(Fault("BLOCKER_DISABLED"));
        }
        record = registration(page, false)
            .await?
            .ok_or(Fault("BLOCKER_NOT_INSTALLED"))?;
    }
    if record["status"] != "ENABLED" || !record["reasons"].as_array().is_some_and(Vec::is_empty) {
        return Err(Fault("BLOCKER_DISABLED"));
    }
    if record["all"] != true {
        return Err(Fault("BLOCKER_PERMISSIONS"));
    }
    internal(page, DASHBOARD).await?;
    let settings = json!({"ids": RULESETS, "init": initialize, "version": record["version"], "source": STORE_URL});
    let valid: bool = page
        .evaluate(include_str!("pages/store-settings.js"), Some(&settings))
        .await
        .map_err(|_| Fault("BLOCKER_SETTINGS_UNAVAILABLE"))?;
    if !valid {
        return Err(Fault("BLOCKER_UNAVAILABLE"));
    }
    let probe = context.new_page().await?;
    let result = crate::localcheck::check(&probe, true).await;
    probe.close().await?;
    result?;
    Ok(json!({"id":STORE_ID,"provider":"store","version":record["version"]}))
}
