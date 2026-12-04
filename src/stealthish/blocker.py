"""Load selected uBlock Origin Lite files. Validate settings without resetting them."""
import asyncio
import json

from patchright.async_api import Error as DriverError

from .blocker_policy import STORE_ID, STORE_URL, store_registration
from .errors import StartupError
from .release import BLOCKER_VERSION, verify_files

RULESETS = {"ublock-filters", "easylist", "easyprivacy", "pgl", "ublock-badware", "urlhaus-full"}


async def extension_call(context, eid, expression, arg=None):
    page = await context.new_page()
    cdp = None
    try:
        await page.goto(f"chrome-extension://{eid}/dashboard.html", wait_until="domcontentloaded")
        cdp = await context.new_cdp_session(page)
        result = await cdp.send("Runtime.evaluate", {
            "expression": f"({expression})({json.dumps(arg)})", "awaitPromise": True, "returnByValue": True,
        })
        if "exceptionDetails" in result:
            raise StartupError("BLOCKER_UNAVAILABLE")
        return result["result"].get("value")
    finally:
        if cdp is not None:
            await cdp.detach()
        await page.close()


async def read_state(context, eid):
    return await extension_call(context, eid, """async () => {
        const config=await chrome.runtime.sendMessage({what:'getCurrentConfig'});
        const o=await chrome.runtime.sendMessage({what:'getOptionsPageData'});
        return {version:chrome.runtime.getManifest().version,
            updateURL:chrome.runtime.getManifest().update_url ?? null,
            options:{defaultFilteringMode:o.defaultFilteringMode,hasOmnipotence:o.hasOmnipotence,
                autoReload:o.autoReload,showBlockedCount:o.showBlockedCount,
                strictBlockMode:o.strictBlockMode,popupBlockMode:o.popupBlockMode},
            enabledRulesets:await chrome.declarativeNetRequest.getEnabledRulesets(),
            imported:await chrome.runtime.sendMessage({what:'getImportedLists'}),
            permissions:await chrome.permissions.getAll(), developerMode:config.developerMode,
            jobs:(await chrome.storage.local.get(['deferredJobs'])).deferredJobs ?? []};
    }""")


def validate_state(data, *, store_version=""):
    try:
        options = data["options"]
        source_ok = (data["version"] == store_version and data["updateURL"] == STORE_URL) if store_version else (
            data["version"] == BLOCKER_VERSION and not data["updateURL"])
        valid = (source_ok
                 and not data["imported"] and not data["developerMode"]
                 and set(data["enabledRulesets"]) == RULESETS
                 and options["defaultFilteringMode"] == 2 and options["hasOmnipotence"]
                 and "<all_urls>" in data["permissions"]["origins"]
                 and all(options[k] is True for k in
                         ("autoReload", "showBlockedCount", "strictBlockMode", "popupBlockMode"))
                 and (bool(store_version) or all(job["name"] == "pruneCSSCache" for job in data["jobs"])))
        if not valid:
            raise ValueError()
    except (KeyError, TypeError, ValueError):
        raise StartupError("BLOCKER_UNAVAILABLE") from None


async def load_bundled(context, path):
    cdp = await context.browser.new_browser_cdp_session()
    try:
        return (await cdp.send('Extensions.loadUnpacked', {'path': str(path)}))['id']
    except DriverError:
        raise StartupError('BLOCKER_INSTALL_FAILED') from None
    finally:
        await cdp.detach()


async def configure_blocker(context, config, release):
    """Explicit first installation only; never reset a configured profile."""
    marker = config.data_dir / "state/blocker.json"
    if marker.exists():
        raise StartupError("BLOCKER_SETUP_REQUIRED")
    verify_files(config.data_dir / "blocker", release.metadata["files"]["blocker"], allow_metadata=True)
    eid = await load_bundled(context, config.data_dir / 'blocker')
    try:
        await asyncio.sleep(1)
        await extension_call(context, eid, """async ids => {
            await chrome.runtime.sendMessage({what:'applyRulesets',enabledRulesets:ids});
            await chrome.runtime.sendMessage({what:'setDefaultFilteringMode',level:2});
            for (const what of ['setAutoReload','setShowBlockedCount','setStrictBlockMode','setPopupBlockMode'])
                await chrome.runtime.sendMessage({what,state:true});
        }""", sorted(RULESETS))
        with marker.open("x") as out:
            json.dump({"id": eid, "version": BLOCKER_VERSION}, out)
        marker.chmod(0o600)
    except DriverError:
        raise StartupError('BLOCKER_SETTINGS_UNAVAILABLE') from None


async def load_blocker(context, config, release):
    path = config.data_dir / "blocker"
    marker = config.data_dir / "state/blocker.json"
    if not marker.is_file():
        raise StartupError("BLOCKER_SETUP_REQUIRED")
    try:
        expected = json.loads(marker.read_text())
        verify_files(path, release.metadata["files"]["blocker"], allow_metadata=True)
        manifest = json.loads((path / "manifest.json").read_text())
        if manifest["version"] != BLOCKER_VERSION or manifest.get("update_url"):
            raise ValueError()
        eid = await load_bundled(context, path)
        if eid != expected["id"] or expected["version"] != BLOCKER_VERSION:
            raise ValueError()
        # Native registration can finish before the selected worker starts.
        await asyncio.sleep(1)
        state = await read_state(context, eid)
        validate_state(state)
        return eid
    except StartupError:
        raise
    except Exception:
        raise StartupError("BLOCKER_UNAVAILABLE") from None


async def start_blocker(context, config, release, *, policy, initialize):
    from .maintenance import write_json

    marker = config.data_dir / "state/blocker.json"
    previous = json.loads(marker.read_bytes()) if marker.is_file() else {}
    if bool(previous) == initialize:
        raise StartupError("BLOCKER_SETUP_REQUIRED")
    use_store = policy != "bundled" or previous.get("provider") == "store"
    if not use_store:
        if initialize:
            await configure_blocker(context, config, release)
        await load_blocker(context, config, release)
        return
    if previous and previous.get("id") != STORE_ID:
        # Do not replace a user's configured provider during an ordinary startup.
        raise StartupError("BLOCKER_PROVIDER_CHANGED")
    version = await store_registration(context, wait=policy == "store")
    try:
        async with asyncio.timeout(8):
            state = await read_state(context, STORE_ID)
    except (DriverError, TimeoutError, StartupError):
        raise StartupError("BLOCKER_SETTINGS_UNAVAILABLE") from None
    validate_state(state, store_version=version)
    record = {"provider": "store", "id": STORE_ID, "version": version}
    if previous != record:
        write_json(marker, record)
