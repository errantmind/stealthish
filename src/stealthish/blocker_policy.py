"""Read Chrome's effective extension policy and Store registration. Never edit policy."""
import asyncio

from patchright.async_api import Error as DriverError

from .errors import StartupError
from .release import STORE_ID, STORE_URL


async def blocker_policy(context):
    page = await context.new_page()
    try:
        async with asyncio.timeout(8):
            await page.goto("chrome://policy/", wait_until="domcontentloaded")
            # Read only the blocker rules from Chrome's resolved policy table, not the registry.
            while True:
                if page.url != "chrome://policy/":
                    raise StartupError("BLOCKER_POLICY_UNAVAILABLE")
                policy = await page.evaluate("""id => {
                    const tables = document.querySelector('policy-app')?.shadowRoot?.querySelectorAll('policy-table');
                    const group = Array.from(tables || [], t => t.dataModel).find(g => g?.id === 'chrome');
                    if (!group) return null;
                    const get = name => {
                        const p = group.policies.find(p => p.name === name);
                        if (p?.error) throw Error('Invalid extension policy');
                        return p?.ignored ? undefined : p?.value;
                    };
                    const settings = get('ExtensionSettings') || {};
                    return {mode:settings[id]?.installation_mode, source:settings[id]?.update_url,
                        defaultMode:settings['*']?.installation_mode,
                        blockedByDefault:(get('ExtensionInstallBlocklist') || []).includes('*'),
                        blocked:(get('ExtensionInstallBlocklist') || []).includes(id),
                        allowed:(get('ExtensionInstallAllowlist') || []).includes(id),
                        forced:(get('ExtensionInstallForcelist') || []).find(v => v.split(';')[0] === id)};
                }""", STORE_ID, isolated_context=False)
                if policy is not None:
                    break
                await asyncio.sleep(0.1)
    except (DriverError, TimeoutError):
        raise StartupError("BLOCKER_POLICY_UNAVAILABLE") from None
    finally:
        await page.close()

    mode = policy.get("mode")
    if policy.get('source') not in {None, STORE_URL}:
        raise StartupError('BLOCKER_POLICY_SOURCE')
    if mode in {"normal_installed", "force_installed"}:
        if policy.get("source") != STORE_URL:
            raise StartupError("BLOCKER_POLICY_SOURCE")
        return 'store'
    if mode in {"blocked", "removed"} or (not mode and policy.get("blocked")):
        raise StartupError("BLOCKER_POLICY_DENIED")
    if not mode and policy.get("forced"):
        if policy["forced"] not in {STORE_ID, f"{STORE_ID};{STORE_URL}"}:
            raise StartupError("BLOCKER_POLICY_SOURCE")
        return 'store'
    if mode not in {None, 'allowed'}:
        raise StartupError('BLOCKER_POLICY_UNAVAILABLE')
    if mode == 'allowed':
        return 'allowlisted'
    if policy.get('defaultMode') in {'blocked', 'removed'}:
        raise StartupError('BLOCKER_POLICY_DENIED')
    if policy['allowed']:
        return 'allowlisted'
    if policy['blockedByDefault']:
        raise StartupError('BLOCKER_POLICY_DENIED')
    return 'unmanaged'


async def _store_record(context, *, wait):
    page = await context.new_page()
    try:
        async with asyncio.timeout(40 if wait else 5):
            while True:
                await page.goto("chrome://extensions-internals/", wait_until="load")
                record = await page.evaluate("""id => {
                    const e = JSON.parse(document.body.innerText).find(e => e.id === id);
                    return e ? {status:e.registry_status, store:e.creation_flags.includes('FROM_WEBSTORE'),
                        reasons:e.disable_reasons, version:e.version,
                        allHosts:e.permissions?.active?.explicit_hosts?.includes('<all_urls>')} : null;
                }""", STORE_ID)
                if record is not None or not wait:
                    break
                await asyncio.sleep(1)
    except TimeoutError:
        raise StartupError("BLOCKER_STORE_TIMEOUT") from None
    except DriverError:
        raise StartupError("BLOCKER_SETTINGS_UNAVAILABLE") from None
    finally:
        await page.close()
    if record is not None and not record['store']:
        raise StartupError('BLOCKER_POLICY_SOURCE')
    return record


async def enable_initial_store(context):
    # Only called after this installation observed the ID absent in its new profile.
    record = await _store_record(context, wait=True)
    if record['status'] == 'ENABLED' and record['reasons'] == []:
        return
    if record['status'] != 'DISABLED' or record['reasons'] != ['DISABLE_EXTERNAL_EXTENSION']:
        raise StartupError('BLOCKER_DISABLED')
    page = await context.new_page()
    try:
        async with asyncio.timeout(8):
            await page.goto('chrome://extensions/', wait_until='domcontentloaded')
            await page.evaluate("""async id => {
                if (location.href !== 'chrome://extensions/') throw Error('Unexpected page');
                await new Promise((resolve, reject) => chrome.management.setEnabled(id, true, () => {
                    if (chrome.runtime.lastError) reject(Error('Extension not enabled'));
                    else resolve();
                }));
            }""", STORE_ID, isolated_context=False)
    except (DriverError, TimeoutError):
        raise StartupError('BLOCKER_DISABLED') from None
    finally:
        await page.close()
    # start_blocker independently reads the registration and checks status and grants.


async def store_registration(context, *, wait, missing_ok=False):
    record = await _store_record(context, wait=wait)
    if record is None:
        if missing_ok:
            return None
        raise StartupError('BLOCKER_NOT_INSTALLED')
    if record['reasons'] != [] or record['status'] != 'ENABLED':
        raise StartupError("BLOCKER_DISABLED")
    if not record.get("allHosts"):
        raise StartupError("BLOCKER_PERMISSIONS")
    return record["version"]
