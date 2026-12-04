"""Configure the official Store blocker once. Validate every launch."""
import asyncio
import json

from patchright.async_api import Error as DriverError

from .blocker_policy import store_registration
from .errors import StartupError
from .release import STORE_ID, STORE_URL, verify_files

RULESETS = {'ublock-filters', 'easylist', 'easyprivacy', 'pgl', 'ublock-badware', 'urlhaus-full'}


async def extension_call(context, eid, expression, arg=None):
    page = await context.new_page()
    cdp = None
    try:
        await page.goto(f'chrome-extension://{eid}/dashboard.html', wait_until='domcontentloaded')
        cdp = await context.new_cdp_session(page)
        result = await cdp.send('Runtime.evaluate', {
            'expression': f'({expression})({json.dumps(arg)})', 'awaitPromise': True, 'returnByValue': True,
        })
        if 'exceptionDetails' in result:
            raise StartupError('BLOCKER_SETTINGS_UNAVAILABLE')
        return result['result'].get('value')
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
            permissions:await chrome.permissions.getAll(), developerMode:config.developerMode};
    }""")


def validate_state(data, *, store_version):
    try:
        options = data['options']
        valid = (data['version'] == store_version and data['updateURL'] == STORE_URL
                 and not data['imported'] and not data['developerMode']
                 and set(data['enabledRulesets']) == RULESETS
                 and options['defaultFilteringMode'] == 2 and options['hasOmnipotence']
                 and '<all_urls>' in data['permissions']['origins']
                 and all(options[k] is True for k in
                         ('autoReload', 'showBlockedCount', 'strictBlockMode', 'popupBlockMode')))
        if not valid:
            raise ValueError()
    except (KeyError, TypeError, ValueError):
        raise StartupError('BLOCKER_UNAVAILABLE') from None


async def migrate_settings(context, root, previous):
    """One-time transfer using uBOL's own backup format under the activation lock."""
    from .maintenance import MARKER, release_path
    record = json.loads((root / MARKER).read_bytes())
    old = release_path(root, record['previous'])
    files = json.loads((old / 'manifest.json').read_bytes())['files']['blocker']
    path = root / 'blocker'
    verify_files(path, files, allow_metadata=True)
    cdp = await context.browser.new_browser_cdp_session()
    try:
        eid = (await cdp.send('Extensions.loadUnpacked', {'path': str(path)}))['id']
        if eid != previous['id'] or eid == STORE_ID:
            raise StartupError('BLOCKER_PROVIDER_CHANGED')
        export = """async () => {
            const api = await import(chrome.runtime.getURL('js/backup-restore.js'));
            return api.backupToObject(await chrome.runtime.sendMessage({what:'getOptionsPageData'}));
        }"""
        data = await extension_call(context, eid, export)
        if not isinstance(data, dict) or 'filteringModes' not in data or len(json.dumps(data)) > 4_000_000:
            raise StartupError('BLOCKER_MIGRATION_FAILED')
        await cdp.send('Extensions.uninstall', {'id': eid})
        await extension_call(context, STORE_ID, """async data => {
            const api = await import(chrome.runtime.getURL('js/backup-restore.js'));
            await api.restoreFromObject(data);
        }""", data)
        saved = await extension_call(context, STORE_ID, export)
        # The new Store version can differ; compare the actual settings.
        if not isinstance(saved, dict) or {k:v for k,v in saved.items() if k != 'version'} != {
                k:v for k,v in data.items() if k != 'version'}:
            raise StartupError('BLOCKER_MIGRATION_FAILED')
    except (DriverError, TimeoutError):
        raise StartupError('BLOCKER_MIGRATION_FAILED') from None
    finally:
        await cdp.detach()


async def start_blocker(context, config, *, maintenance, initialize):
    from .maintenance import write_json
    marker = config.data_dir / 'state/blocker.json'
    prior = json.loads(marker.read_bytes()) if marker.is_file() else {}
    if bool(prior) == initialize:
        raise StartupError('BLOCKER_SETUP_REQUIRED')
    version = await store_registration(context, wait=maintenance)
    if prior and (prior.get('provider') != 'store' or prior.get('id') != STORE_ID):
        if not maintenance or set(prior) != {'id', 'version'}:
            raise StartupError('BLOCKER_PROVIDER_CHANGED')
        await migrate_settings(context, config.data_dir, prior)
    try:
        async with asyncio.timeout(10):
            if initialize:
                await extension_call(context, STORE_ID, """async ids => {
                    await chrome.runtime.sendMessage({what:'applyRulesets',enabledRulesets:ids});
                    await chrome.runtime.sendMessage({what:'setDefaultFilteringMode',level:2});
                    for (const what of ['setAutoReload','setShowBlockedCount','setStrictBlockMode','setPopupBlockMode'])
                        await chrome.runtime.sendMessage({what,state:true});
                }""", sorted(RULESETS))
            state = await read_state(context, STORE_ID)
    except (DriverError, TimeoutError):
        raise StartupError('BLOCKER_SETTINGS_UNAVAILABLE') from None
    validate_state(state, store_version=version)
    record = {'provider':'store', 'id':STORE_ID, 'version':version}
    if record != prior:
        write_json(marker, record)
