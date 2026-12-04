"""One reversible, user-scoped Windows policy edit during Store provisioning."""
from contextlib import contextmanager
import json
from .release import STORE_ID, STORE_URL
from .errors import StartupError


@contextmanager
def provision_allowlisted_store(effective_settings):
    # Caller has already checked Chrome's effective policy for this exact ID.
    # Do not open HKLM or change wildcard, blocklist, allowlist or force-list policy.
    import winreg
    name = 'ExtensionSettings'
    try:
        key = winreg.CreateKeyEx(winreg.HKEY_CURRENT_USER, r'SOFTWARE\Policies\Google\Chrome',
                                 0, winreg.KEY_READ | winreg.KEY_SET_VALUE | winreg.KEY_WOW64_64KEY)
    except OSError:
        raise StartupError('BLOCKER_POLICY_WRITE') from None
    with key:
        try:
            # Chrome accepts nested keys too. Never shadow a separately managed tree.
            try:
                with winreg.OpenKey(key, name):
                    raise StartupError('BLOCKER_POLICY_CONFLICT')
            except FileNotFoundError:
                pass
            original = None
            try:
                original = winreg.QueryValueEx(key, name)
            except FileNotFoundError:
                pass
            settings = {}
            if original is not None:
                if original[1] != winreg.REG_SZ or len(original[0]) > 65536:
                    raise StartupError('BLOCKER_POLICY_CONFLICT')
                settings = json.loads(original[0])
            if not isinstance(settings, dict) or settings != effective_settings:
                raise StartupError('BLOCKER_POLICY_CONFLICT')
            entry = settings.get(STORE_ID, {})
            if (not isinstance(entry, dict) or entry.get('installation_mode', 'allowed') != 'allowed'
                    or entry.get('update_url', STORE_URL) != STORE_URL):
                raise StartupError('BLOCKER_POLICY_CONFLICT')
            settings[STORE_ID] = {**entry, 'installation_mode': 'normal_installed', 'update_url': STORE_URL}
            updated = json.dumps(settings, ensure_ascii=False, separators=(',', ':'))
            try:
                current = winreg.QueryValueEx(key, name)
            except FileNotFoundError:
                current = None
            if current != original:
                raise StartupError('BLOCKER_POLICY_CONFLICT')
            winreg.SetValueEx(key, name, 0, winreg.REG_SZ, updated)
        except (ValueError, RecursionError):
            raise StartupError('BLOCKER_POLICY_CONFLICT') from None
        except OSError:
            raise StartupError('BLOCKER_POLICY_WRITE') from None
        try:
            yield settings
        except BaseException:
            # Roll back this write only. Never undo an intervening policy refresh.
            try:
                if winreg.QueryValueEx(key, name) == (updated, winreg.REG_SZ):
                    if original is None:
                        winreg.DeleteValue(key, name)
                    else:
                        winreg.SetValueEx(key, name, 0, original[1], original[0])
            except FileNotFoundError:
                pass
            except OSError:
                raise StartupError('BLOCKER_POLICY_ROLLBACK') from None
            raise
