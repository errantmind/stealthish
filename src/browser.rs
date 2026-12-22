//! Retail Chrome and one private Patchright target owner, both behind pipes.
use crate::{blocker, config::Config, data::*, identity};
use playwright_rs::{BrowserContext, BrowserContextOptions, Playwright, api::IgnoreDefaultArgs};
use serde_json::Value;
use std::{path::Path, time::Duration};

// Patchright 1.64.3 matches ignoreDefaultArgs by the entire argument. Keep the
// upstream list pinned so removing partitioning also preserves every other flag.
const DRIVER_DISABLED_FEATURES: &str = concat!(
    "--disable-features=AvoidUnnecessaryBeforeUnloadCheckSync,DestroyProfileOnBrowserClose,",
    "DialMediaRouteProvider,GlobalMediaControls,HttpsUpgrades,LensOverlay,",
    "PaintHolding,ThirdPartyStoragePartitioning,BlockOriginHeaderModificationOnRedirect,",
    "AvoidCorsURLLoaderRestartOnRedirect,Translate,AutoDeElevate,OptimizationHints,NetworkTimeServiceQuerying,AimEnabled,",
    "msForceBrowserSignIn,msEdgeUpdateLaunchServicesPreferredVersion"
);

// Only headless Linux needs an explicit rendering path. Keep Chrome's platform
// selection on Windows and macOS. The software fallback stays enabled.
const LINUX_GPU_ARGS: [&str; 4] = [
    "--enable-gpu",
    "--use-angle=vulkan",
    "--enable-features=Vulkan",
    "--disable-vulkan-surface",
];

pub struct Browser {
    pub(crate) context: BrowserContext,
    driver: Playwright,
    identity: playwright_rs::protocol::CDPSession,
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
        // Calibrate before opening the real profile, including its background workers.
        // The private driver keeps this payload for the next Chrome connection.
        let measured = async {
            let directory = tempfile::Builder::new()
                .prefix("identity-")
                .tempdir_in(root.join("state"))?;
            let calibration_args = {
                let mut args = vec![
                    "--disable-extensions".into(),
                    "--enable-unsafe-swiftshader".into(),
                    "--window-size=1440,1000".into(),
                    "--screen-info={1920x1080}".into(),
                ];
                if cfg!(target_os = "linux") {
                    args.extend(LINUX_GPU_ARGS.map(String::from));
                }
                args
            };
            let calibration = driver
                .chromium()
                .launch_persistent_context_with_options(
                    directory.path().to_str().ok_or(Fault("INVALID_CONFIG"))?,
                    BrowserContextOptions::builder()
                        .executable_path(executable.into())
                        .headless(true)
                        .no_viewport(true)
                        .chromium_sandbox(true)
                        .accept_downloads(false)
                        .timeout(30_000.0)
                        .args(calibration_args)
                        .build(),
                )
                .await?;
            let capture = async {
                let page = calibration.new_page().await?;
                let payload = identity::payload(&crate::localcheck::check(&page, false).await?)?;
                let cdp = calibration
                    .browser()
                    .ok_or(Fault("BROWSER_ERROR"))?
                    .new_browser_cdp_session()
                    .await?;
                cdp.send("Stealthish.prepareIdentity", Some(payload.clone()))
                    .await?;
                cdp.detach().await?;
                Ok::<_, Fault>(payload)
            }
            .await;
            let closed = calibration.close().await;
            let payload = capture?;
            closed?;
            Ok::<_, Fault>(payload)
        };
        let payload = match tokio::time::timeout(Duration::from_secs(45), measured)
            .await
            .unwrap_or(Err(Fault("IDENTITY_INVALID")))
        {
            Ok(payload) => payload,
            Err(error) => {
                let _ = driver.shutdown().await;
                return Err(error);
            }
        };
        let launch = |first_run: bool| {
            let features = DRIVER_DISABLED_FEATURES.replace(",ThirdPartyStoragePartitioning,", ",");
            let mut args = vec![
                format!("{features},UACHOverrideBlank"),
                format!(
                    "--user-agent={}",
                    payload["userAgent"].as_str().expect("validated user agent")
                ),
                // Preserve the user's explicit software-renderer fallback choice.
                "--enable-unsafe-swiftshader".into(),
                "--window-size=1440,1000".into(),
            ];
            if config.headless {
                args.push("--screen-info={1920x1080}".into());
            }
            if cfg!(target_os = "linux") && config.headless {
                args.extend(LINUX_GPU_ARGS.map(String::from));
            }
            if first_run {
                assert!(cfg!(windows) && maintenance && initialize);
                args.push("--force-first-run".into());
            }
            let ignored = [
                "--disable-extensions",
                "--disable-default-apps",
                "--disable-background-networking",
                "--disable-component-update",
                DRIVER_DISABLED_FEATURES,
                // Persistent cookies must use Chrome's real Keychain across upgrades.
                #[cfg(target_os = "macos")]
                "--use-mock-keychain",
                #[cfg(target_os = "macos")]
                "--password-store=basic",
            ];
            let options = BrowserContextOptions::builder()
                .args(args)
                .executable_path(executable.into())
                .headless(config.headless)
                .no_viewport(true)
                .chromium_sandbox(true)
                .timeout(60_000.0)
                .accept_downloads(true)
                .ignore_default_args(IgnoreDefaultArgs::Array(ignored.map(String::from).into()));
            driver
                .chromium()
                .launch_persistent_context_with_options(profile, options.build())
        };
        let mut context = match launch(false).await {
            Ok(context) => context,
            Err(error) => {
                let _ = driver.shutdown().await;
                return Err(error.into());
            }
        };
        let checked = async {
            let mut page = context.new_page().await?;
            let policy_installs = blocker::policy(&page).await?;
            let initial = cfg!(any(windows, target_os = "macos"))
                && maintenance
                && initialize
                && !policy_installs
                && blocker::registration(&page, false).await?.is_none();
            if initial {
                context.close().await?;
                // On Mac the Store registration belongs to this user-data directory,
                // not the signed application or Chrome's default profile. It is
                // retained with the profile and never rewritten during an upgrade.
                #[cfg(target_os = "macos")]
                blocker::register(&Path::new(profile).join("External Extensions"))?;
                context = launch(cfg!(windows)).await?;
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
                #[cfg(target_os = "macos")]
                {
                    let private_launch: bool = page.evaluate(r#"() => {
                        const line = document.getElementById('command_line')?.textContent || '';
                        return !line.includes('--use-mock-keychain') && line.includes('--disable-updater-scheduler');
                    }"#, None::<&()>).await.map_err(|_| Fault("MACOS_LAUNCH_POLICY"))?;
                    if !private_launch {
                        return Err(Fault("MACOS_LAUNCH_POLICY"));
                    }
                }
            }
            let record = blocker::verify(&context, &page, initialize, maintenance, initial).await?;
            let cdp = context
                .browser()
                .ok_or(Fault("BROWSER_ERROR"))?
                .new_browser_cdp_session()
                .await?;
            let status = cdp.send("Stealthish.identityStatus", None).await?;
            if status["result"]["configured"] != true || status["result"]["errors"] != 0 {
                return Err(Fault("IDENTITY_INVALID"));
            }
            if config.headless && !maintenance {
                driver
                    .selectors()
                    .register("observed", include_str!("pages/reference.js"), Some(true))
                    .await?;
            }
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
                .set_default_timeout(config.action_timeout_ms() as f64)
                .await;
            context
                .set_default_navigation_timeout(config.navigation_timeout * 1000.0)
                .await;
            Ok((record, cdp))
        };
        match tokio::time::timeout(Duration::from_secs(120), checked)
            .await
            .unwrap_or(Err(Fault("BLOCKER_UNAVAILABLE")))
        {
            Ok((record, identity)) => Ok(Self {
                driver,
                context,
                identity,
                blocker: record,
            }),
            Err(e) => {
                let _ = context.close().await;
                let _ = driver.shutdown().await;
                Err(e)
            }
        }
    }
    pub async fn check_identity(&self, response: &mut Value) -> Result<()> {
        let status = self
            .identity
            .send("Stealthish.identityStatus", None)
            .await?;
        if status["result"]["configured"] != true || status["result"]["errors"] != 0 {
            return Err(Fault("IDENTITY_INVALID"));
        }
        if status["result"]["popupClosed"] == true {
            response["warnings"].as_array_mut().expect("response warnings").push(
                serde_json::json!("A new window failed initialization and was closed. The original action was not repeated."),
            );
        }
        Ok(())
    }
    pub async fn close(&self) -> Result<()> {
        let context = self.context.close().await;
        let driver = self.driver.shutdown().await;
        context?;
        driver?;
        Ok(())
    }
}
