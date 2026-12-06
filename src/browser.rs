//! The only browser that runs is the selected private retail Chrome. The stock
//! Node driver owns Chrome's private pipe; there is no network control port.
use crate::{blocker, config::Config, data::*};
use playwright_rs::{BrowserContext, BrowserContextOptions, Playwright, api::IgnoreDefaultArgs};
use serde_json::Value;
use std::{path::Path, time::Duration};

// Playwright 1.64.0 matches ignoreDefaultArgs by the entire argument, not by feature.
// Replace that one argument; keep the stock driver and all its other switches.
const DRIVER_DISABLED_FEATURES: &str = concat!(
    "--disable-features=AvoidUnnecessaryBeforeUnloadCheckSync,DestroyProfileOnBrowserClose,",
    "DialMediaRouteProvider,GlobalMediaControls,HttpsUpgrades,LensOverlay,MediaRouter,",
    "PaintHolding,ThirdPartyStoragePartitioning,BlockOriginHeaderModificationOnRedirect,",
    "Translate,AutoDeElevate,OptimizationHints,NetworkTimeServiceQuerying,AimEnabled,",
    "msForceBrowserSignIn,msEdgeUpdateLaunchServicesPreferredVersion"
);

pub struct Browser {
    pub(crate) context: BrowserContext,
    driver: Playwright,
    pub blocker: Value,
}
impl Browser {
    pub async fn open(
        root: &Path,
        config: &Config,
        maintenance: bool,
        initialize: bool,
    ) -> Result<Self> {
        let release = root.join("releases").join(release_id(&config.release)?);
        // Use the driver's supported configuration. Do not change process-wide
        // environment from inside a multithreaded Rust application.
        if std::env::var_os("PLAYWRIGHT_DRIVER_PATH").as_deref()
            != Some(release.join("driver").as_os_str())
            || ["NODE_OPTIONS", "PLAYWRIGHT_CLI_JS", "PLAYWRIGHT_NODE_EXE"]
                .iter()
                .any(|k| std::env::var_os(k).is_some())
        {
            return Err(Fault("DRIVER_ENVIRONMENT"));
        }
        let executable = release.join(CHROME);
        let executable = executable.to_str().ok_or(Fault("INVALID_CONFIG"))?;
        let profile = root.join("profile");
        private_dir(&profile)?;
        let profile = profile.to_str().ok_or(Fault("INVALID_CONFIG"))?;
        let driver = Playwright::launch().await?;
        let launch = |first: bool| {
            let mut args =
                vec![DRIVER_DISABLED_FEATURES.replace(",ThirdPartyStoragePartitioning,", ",")];
            if first {
                args.push("--force-first-run".into());
            }
            let options = BrowserContextOptions::builder()
                .args(args)
                .executable_path(executable.into())
                .headless(config.headless)
                .chromium_sandbox(true)
                .timeout(60_000.0)
                .accept_downloads(false)
                .ignore_default_args(IgnoreDefaultArgs::Array(
                    [
                        "--disable-extensions",
                        "--disable-default-apps",
                        "--disable-background-networking",
                        "--disable-component-update",
                        DRIVER_DISABLED_FEATURES,
                    ]
                    .map(String::from)
                    .into(),
                ));
            driver
                .chromium()
                .launch_persistent_context_with_options(profile, options.build())
        };
        let mut context = launch(false).await?;
        let checked = async {
            let mut page = context.new_page().await?;
            let policy_installs = blocker::policy(&page).await?;
            let initial = cfg!(windows)
                && maintenance
                && initialize
                && !policy_installs
                && blocker::registration(&page, false).await?.is_none();
            if initial {
                context.close().await?;
                context = launch(true).await?;
                page = context.new_page().await?;
                blocker::policy(&page).await?;
            }
            // On activation only, catch a driver change that puts the privacy override back.
            if maintenance {
                let fault = Fault("BROWSER_LAUNCH_POLICY");
                page.goto("chrome://version/", None)
                    .await
                    .map_err(|_| fault)?;
                let safe: bool = page.evaluate(r#"() => {
                    if (location.href !== 'chrome://version/') return false;
                    const line = document.getElementById('command_line')?.textContent;
                    if (!line || line.length > 65536) return false;
                    const lists = Array.from(line.matchAll(/(?:^|[\s"])--disable-features=(?:"([^"]*)"|([^\s"]+))/g));
                    return lists.length > 0 && lists.every(([, quoted, plain]) =>
                        (quoted ?? plain).split(',').every(f => f.split(/[<:]/, 1)[0] !== 'ThirdPartyStoragePartitioning'));
                }"#, None::<&()>).await.map_err(|_| fault)?;
                if !safe {
                    return Err(fault);
                }
            }
            let record = blocker::verify(&context, &page, initialize, maintenance, initial).await?;
            let blank = context.new_page().await?;
            use playwright_rs::server::channel_owner::ChannelOwner;
            let pages = context.pages();
            if pages.len() > 64 {
                return Err(Fault("TAB_LIMIT"));
            }
            for tab in pages {
                if !tab.is_closed() && tab.guid() != blank.guid() {
                    tab.close().await?;
                }
            }
            context
                .set_default_timeout(config.action_timeout * 1000.0)
                .await;
            context
                .set_default_navigation_timeout(config.navigation_timeout * 1000.0)
                .await;
            Ok(record)
        };
        match tokio::time::timeout(Duration::from_secs(120), checked)
            .await
            .unwrap_or(Err(Fault("BLOCKER_UNAVAILABLE")))
        {
            Ok(record) => Ok(Self {
                driver,
                context,
                blocker: record,
            }),
            Err(e) => {
                let _ = context.close().await;
                let _ = driver.shutdown().await;
                Err(e)
            }
        }
    }
    pub async fn close(&self) -> Result<()> {
        let context = self.context.close().await;
        let driver = self.driver.shutdown().await;
        context?;
        driver?;
        Ok(())
    }
}
