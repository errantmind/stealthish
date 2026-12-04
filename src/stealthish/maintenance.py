"""Foreground preparation, activation, and profile-safe recovery. No updater service."""
from contextlib import nullcontext
from dataclasses import asdict, replace
from datetime import datetime, timezone
from importlib import metadata
import hashlib
import json
import os
from pathlib import Path
import shutil
import shlex
import subprocess
import sys
import sysconfig
import uuid
import venv

from .acquire import acquire
from .compatibility import adapt_driver
from .config import RELEASE_ID, SessionConfig
from .errors import MESSAGES, StartupError
from .host import ENV_PYTHON, NODE, WINDOWS, target_key, windows_distribution
from .ownership import ProfileLock, private_directory
from .release import (VERSION, BROWSER_VERSION, BLOCKER_VERSION, DRIVER_VERSION,
                      DEPENDENCIES, child, digest, verify_files)

MARKER = "state/maintenance-in-progress.json"


def write_file(path: Path, data: bytes):
    private_directory(path.parent)
    temporary = path.with_name(path.name + "." + uuid.uuid4().hex + ".tmp")
    try:
        with temporary.open("xb") as out:
            out.write(data)
            out.flush()
            os.fsync(out.fileno())
        temporary.chmod(0o600)
        if WINDOWS:
            import ctypes
            from ctypes import wintypes
            move = ctypes.WinDLL('kernel32', use_last_error=True).MoveFileExW
            move.argtypes = (wintypes.LPCWSTR, wintypes.LPCWSTR, wintypes.DWORD)
            move.restype = wintypes.BOOL
            if not move(str(temporary), str(path), 0x1 | 0x8):  # replace existing, write through
                raise ctypes.WinError(ctypes.get_last_error())
        else:
            temporary.replace(path)
            fd = os.open(path.parent, os.O_RDONLY | os.O_DIRECTORY)
            try:
                os.fsync(fd)
            finally:
                os.close(fd)
    finally:
        temporary.unlink(missing_ok=True)


def write_json(path, value):
    write_file(path, (json.dumps(value, indent=2) + "\n").encode())


def config_bytes(config):
    values = {"schema_version": 1, **asdict(config)}
    values["data_dir"] = str(config.data_dir)
    return ("\n".join(f"{key} = {json.dumps(value, ensure_ascii=False)}" for key, value in values.items()) + "\n").encode()


def hashes(root):
    return {p.relative_to(root).as_posix(): digest(p)
            for p in sorted(root.rglob("*")) if p.is_file() and "__pycache__" not in p.parts}


def release_path(root, name):
    if not isinstance(name, str) or not RELEASE_ID.fullmatch(name):
        raise StartupError("INVALID_CONFIG")
    return child(root / "releases", name)


def environment(release):
    """Copy only the installed, pinned distributions into a new fixed-path venv."""
    expected = {"stealthish": VERSION, **DEPENDENCIES}
    distributions = []
    for name, wanted in expected.items():
        dist = metadata.distribution(name)
        if dist.version != wanted or not dist.files:
            raise StartupError("RELEASE_INVALID")
        direct = dist.read_text("direct_url.json")
        if direct and json.loads(direct).get("dir_info", {}).get("editable"):
            raise StartupError("RELEASE_INVALID")
        distributions.append(dist)
    target = release / "env"
    venv.EnvBuilder(with_pip=False, symlinks=not WINDOWS).create(target)
    site = target / Path(sysconfig.get_path("purelib")).relative_to(sys.prefix)
    private_directory(site)
    for dist in distributions:
        base = Path(dist.locate_file("")).resolve()
        for entry in dist.files:
            # Console scripts are outside site-packages. The product runs with -m.
            if ".." in entry.parts or "__pycache__" in entry.parts or str(entry).endswith(".pyc"):
                continue
            source = Path(dist.locate_file(entry))
            if source.is_symlink() or not source.resolve().is_relative_to(base):
                raise StartupError("RELEASE_INVALID")
            destination = child(site, entry.as_posix())
            private_directory(destination.parent)
            shutil.copy2(source, destination)
    package = site / "stealthish"
    if hashes(package) != hashes(Path(__file__).parent):
        raise StartupError("RELEASE_INVALID")
    return site


def prepare(data_dir: Path, name: str, *, _lock=None):
    target_key()
    root = data_dir.expanduser().resolve()
    with (nullcontext(_lock) if _lock else ProfileLock(root)):
        if (root / MARKER).exists():
            raise StartupError("MAINTENANCE_REQUIRED")
        target = release_path(root, name)
        if target.exists():
            raise StartupError("RELEASE_EXISTS")
        private_directory(target)
        try:
            browser = windows_distribution()['target']['browser'] if WINDOWS else None
            provenance = acquire(root / "downloads", target, browser_artifact=browser)
            import patchright
            driver = Path(patchright.__file__).parent / "driver"
            shutil.copytree(driver / "package", target / "driver/package")
            shutil.copy2(driver / NODE, target / "driver" / NODE)
            bundle = target / "driver/package/lib/coreBundle.js"
            bundle.write_bytes(adapt_driver(bundle.read_bytes()))
            site = environment(target)
            manifest = {
                "schemaVersion": 1, "release": name, "appVersion": VERSION,
                "platform": sys.platform, "architecture": "x86_64",
                "browserExecutable": browser['executable'] if browser else 'chrome',
                "browserVersion": browser['version'] if browser else BROWSER_VERSION,
                "driverVersion": DRIVER_VERSION, "blockerVersion": BLOCKER_VERSION,
                "dependencyVersions": DEPENDENCIES,
                "files": {area: hashes(target / area) for area in ("browser", "driver", "blocker")},
                "runtimeFiles": hashes(Path(__file__).parent),
                "environmentPath": site.relative_to(target).as_posix(),
                "environmentFiles": hashes(site), "pythonVersion": sys.version.split()[0],
                "provenance": provenance,
                "validation": {"status": "PREPARED", "liveSites": "NOT_CHECKED"},
            }
            write_json(target / "manifest.json", manifest)
        except BaseException:
            # This new directory has never been selected and contains no user profile.
            shutil.rmtree(target)
            raise
    return {"code": "OK", "release": name, "appVersion": VERSION, "selected": False,
            "next": "Activate explicitly. No browser or existing profile was opened."}


def inventory(root):
    result = {}
    if not root.exists():
        return result
    for path in sorted(root.rglob("*")):
        name = path.relative_to(root).as_posix()
        if path.is_symlink():
            result[name] = {"link": os.readlink(path)}
        elif path.is_file():
            result[name] = {"sha256": digest(path)}
        elif path.is_dir():
            result[name] = {"directory": True}
        else:
            raise StartupError("BACKUP_FAILED")
    return result


def copy_state(source, target):
    if source.is_symlink():
        raise StartupError("BACKUP_FAILED")
    if source.is_dir():
        shutil.copytree(source, target, symlinks=True)
    else:
        private_directory(target.parent)
        shutil.copy2(source, target)


def stamp():
    return datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ") + "-" + uuid.uuid4().hex[:8]


def require_closed_profile(root):
    if WINDOWS:
        import _winapi
        # Retail Chrome holds profile/lockfile for writing with delete-on-close.
        # OPEN_EXISTING: never create, truncate, delete, or steal Chrome's lock.
        try:
            handle = _winapi.CreateFile(str(root / 'profile/lockfile'), 0, 0, 0, 3, 0x80, 0)
        except FileNotFoundError:
            return
        except OSError as error:
            if error.winerror in {5, 32}:
                raise StartupError('PROFILE_BUSY') from None
            raise
        _winapi.CloseHandle(handle)
    else:
        profile_lock = root / 'profile/SingletonLock'
        if profile_lock.exists() or profile_lock.is_symlink():
            raise StartupError('PROFILE_BUSY')


def backup(root):
    require_closed_profile(root)
    saved = root / "recovery" / stamp()
    private_directory(saved)
    names = ("profile", "blocker", "config.toml", "state/blocker.json")
    present, recorded = [], {}
    profile = root / 'profile'

    def ignore_cache(directory, entries):
        parent = Path(directory)
        if parent.parent == profile and (parent.name == 'Default' or
                (parent.name.startswith('Profile ') and parent.name[8:].isdecimal())):
            return {'Cache', 'Code Cache', 'GPUCache'}.intersection(entries)
        return ()

    def copy_file(source, destination):
        # Compute the recovery digest from the same bytes we copy. Don't reopen either file.
        source, destination = Path(source), Path(destination)
        if not source.is_file() or source.is_symlink():
            raise StartupError('BACKUP_FAILED')
        checksum = hashlib.sha256()
        with source.open('rb') as src, destination.open('xb') as out:
            while block := src.read(1024 * 1024):
                out.write(block)
                checksum.update(block)
            out.flush()
            os.fsync(out.fileno())
        shutil.copystat(source, destination)
        recorded[destination.relative_to(saved).as_posix()] = {'sha256': checksum.hexdigest()}
        return destination

    try:
        for name in names:
            source = root / name
            if source.is_symlink():
                raise StartupError('BACKUP_FAILED')
            if not source.exists():
                continue
            destination = saved / name
            if source.is_dir():
                shutil.copytree(source, destination, symlinks=True, copy_function=copy_file,
                                ignore=ignore_cache if source == profile else None)
            else:
                private_directory(destination.parent)
                copy_file(source, destination)
            present.append(name)
        # Keep the existing recovery format, including empty directories and links.
        for directory, dirs, files in os.walk(saved, topdown=False):
            parent = Path(directory)
            for entry in (*dirs, *files):
                path = parent / entry
                key = path.relative_to(saved).as_posix()
                if key not in recorded:
                    recorded[key] = {'link': os.readlink(path)} if path.is_symlink() else {'directory': True}
            if not WINDOWS:
                fd = os.open(directory, os.O_RDONLY | os.O_DIRECTORY)
                try:
                    os.fsync(fd)
                finally:
                    os.close(fd)
        write_json(saved / "backup.json", {"present": present, "files": recorded})
    except BaseException:
        # Keep an incomplete copy for inspection; it is never selected for recovery.
        raise StartupError("BACKUP_FAILED") from None
    return {"backup": saved.name, "sha256": digest(saved / "backup.json")}


def verify_backup(root, record):
    saved = child(root / "recovery", record["backup"])
    if digest(saved / "backup.json") != record["sha256"]:
        raise StartupError("BACKUP_FAILED")
    data = json.loads((saved / "backup.json").read_text())
    actual = inventory(saved)
    actual.pop("backup.json", None)
    if actual != data["files"]:
        raise StartupError("BACKUP_FAILED")
    if set(data["present"]) - {"profile", "blocker", "config.toml", "state/blocker.json"}:
        raise StartupError("BACKUP_FAILED")
    return saved, data["present"]


def verify_startup(root, name, lock, *, initialize=False):
    release = release_path(root, name)
    python = release / 'env' / ENV_PYTHON
    if not python.is_file():
        raise StartupError("RELEASE_INVALID")
    command = [str(python), "-I", "-B", "-m", "stealthish", "_verify",
               "--data-dir", str(root), "--release", name]
    if initialize:
        command.append("--initialize")
    try:
        if WINDOWS:
            import _winapi
            import msvcrt
            process = _winapi.GetCurrentProcess()
            handle = _winapi.DuplicateHandle(process, msvcrt.get_osfhandle(lock.fd), process, 0,
                                             True, _winapi.DUPLICATE_SAME_ACCESS)
            try:
                startup = subprocess.STARTUPINFO()
                startup.lpAttributeList = {'handle_list': [handle]}
                result = subprocess.run([*command, '--owner-fd', str(handle)], startupinfo=startup,
                                        close_fds=True, capture_output=True, timeout=180, check=False)
            finally:
                _winapi.CloseHandle(handle)
        else:
            result = subprocess.run([*command, '--owner-fd', str(lock.fd)], pass_fds=(lock.fd,),
                                    capture_output=True, timeout=180, check=False)
    except subprocess.TimeoutExpired:
        raise StartupError("MAINTENANCE_REQUIRED") from None
    if result.returncode:
        # Forward a known blocker code only, never raw subprocess diagnostics.
        for line in reversed(result.stderr.splitlines()):
            code = line.partition(b":")[0].decode("ascii", errors="replace")
            if code.startswith("BLOCKER_") and code in MESSAGES:
                raise StartupError(code)
        raise StartupError("MAINTENANCE_REQUIRED")


async def verify_child(root, name, fd, initialize):
    from .session import BrowserSession
    lock = ProfileLock.adopt(root, fd)
    session = BrowserSession(SessionConfig(root, name))
    try:
        await session._maintenance_open(lock, initialize=initialize)
    finally:
        await session.close()
        lock.close()


def launcher(root):
    # The launcher selects an immutable release environment. It has no browser logic.
    data = '''import os
from pathlib import Path
import re
import sys
import tomllib
root = Path(sys.argv[1]).resolve()
try:
    name = tomllib.loads((root / "config.toml").read_text(encoding='utf-8'))["release"]
    if not isinstance(name, str) or not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,79}", name):
        raise ValueError()
    python = root / 'releases' / name / 'env' / ('Scripts/python.exe' if os.name == 'nt' else 'bin/python')
    args = sys.argv[2:] or ["status"]
    command = [str(python), '-I', '-B', '-m', 'stealthish', *args, '--data-dir', str(root)]
    if os.name == 'nt':
        import subprocess
        sys.exit(subprocess.call(command))
    os.execv(python, command)
except (OSError, KeyError, ValueError):
    sys.exit("No usable selected release. Use explicit setup or recovery.")
'''
    # Use the fixed base interpreter, including managed Python. No system
    # Python or shell PATH change is required. Quote paths with spaces safely.
    python = str(Path(sys._base_executable).resolve())
    if WINDOWS:
        write_file(root / 'state/select_release.py', data.encode())
        base = Path(python)
        interpreter = ('%~dp0' + str(base.relative_to(root)).replace('%', '%%')
                       if base.is_relative_to(root) else python.replace('%', '%%'))
        script = ('@echo off\r\nsetlocal DisableDelayedExpansion\r\n"' + interpreter +
                  '" -I -B "%~dp0state\\select_release.py" "%~dp0." %*\r\nexit /b %errorlevel%\r\n')
        write_file(root / 'stealthish.cmd', script.encode('mbcs'))
        return
    script = "#!/bin/sh\nexec " + shlex.quote(python) + " -I -B -c " + shlex.quote(data)
    script += " " + shlex.quote(str(root)) + ' "$@"\n'
    write_file(root / "stealthish", script.encode())
    (root / "stealthish").chmod(0o700)


def activate(data_dir: Path, name: str, *, _lock=None, _automatic=None, _progress=None):
    target_key()
    root = data_dir.expanduser().resolve()
    with (nullcontext(_lock) if _lock else ProfileLock(root)) as lock:
        if (root / MARKER).exists():
            raise StartupError("MAINTENANCE_REQUIRED")
        target = release_path(root, name)
        manifest = json.loads((target / "manifest.json").read_text())
        if (manifest.get("release") != name or manifest.get("schemaVersion") != 1
                or set(manifest.get("files", {})) != {"browser", "driver", "blocker"}):
            raise StartupError("RELEASE_INVALID")
        # Automatic setup just prepared these files under this same lock. Manual
        # activation can select an older prepared directory; audit that case here.
        if not _automatic:
            for area, files in manifest['files'].items():
                verify_files(target / area, files)
            verify_files(child(target, manifest['environmentPath']), manifest['environmentFiles'], ignore_bytecode=True)
        old = SessionConfig.load(root / "config.toml") if (root / "config.toml").exists() else None
        if old:
            if old.data_dir != root or old.release == name:
                raise StartupError('INVALID_CONFIG')
            previous = json.loads((release_path(root, old.release) / 'manifest.json').read_bytes())
            if tuple(map(int, previous['browserVersion'].split('.'))) > tuple(map(int, manifest['browserVersion'].split('.'))):
                raise StartupError('PROFILE_DOWNGRADE_BLOCKED')
        if not old and ((root / "profile").exists() and any((root / "profile").iterdir())):
            raise StartupError("INVALID_CONFIG")
        if _progress:
            _progress('back-up-saved-profile')
        record = backup(root)
        record.update({"candidate": name, "previous": old.release if old else None})
        if _automatic:
            record["automaticSetup"] = _automatic
        write_json(root / MARKER, record)
        blocker = root / "blocker"
        if blocker.exists():
            shutil.rmtree(blocker)
        shutil.copytree(target / "blocker", blocker)
        config = replace(old, release=name) if old else SessionConfig(root, name)
        write_file(root / "config.toml", config_bytes(config))
        if old:
            marker = json.loads((root / "state/blocker.json").read_text())
            if marker.get("provider") != "store":
                marker["version"] = manifest["blockerVersion"]
                write_json(root / "state/blocker.json", marker)
        if _progress:
            _progress('start-browser-and-check-filtering')
        verify_startup(root, name, lock, initialize=old is None)
        write_json(root / "state/previous.json", record)
        launcher(root)
        (root / MARKER).unlink()
    return {"code": "OK", "release": name, "previous": record["previous"],
            "launcher": str(root / ('stealthish.cmd' if WINDOWS else 'stealthish')), "recovery": record["backup"],
            "next": "Use real browsing tasks. Startup did not prove account or live-site acceptance."}


def recover(data_dir: Path, *, accept_data_loss=False, _lock=None):
    target_key()
    if not accept_data_loss:
        raise StartupError("RECOVERY_CONFIRMATION_REQUIRED")
    root = data_dir.expanduser().resolve()
    with (nullcontext(_lock) if _lock else ProfileLock(root)) as lock:
        pending = root / MARKER
        record_path = pending if pending.exists() else root / "state/previous.json"
        if not record_path.exists():
            raise StartupError("NO_RECOVERY")
        record = json.loads(record_path.read_text())
        if record.get("restored"):
            raise StartupError("NO_RECOVERY")
        saved, present = verify_backup(root, record)
        require_closed_profile(root)
        write_json(pending, record)
        # Preserve post-update data rather than erase it. Repeating interrupted
        # recovery creates another kept copy, then restores the same verified backup.
        failed = root / "recovery" / ("kept-" + stamp())
        private_directory(failed)
        for name in ("profile", "blocker", "config.toml", "state/blocker.json"):
            source = root / name
            if source.is_symlink():
                raise StartupError("BACKUP_FAILED")
            if source.exists():
                destination = failed / name
                private_directory(destination.parent)
                source.rename(destination)
            if name in present:
                copy_state(saved / name, source)
        if record["previous"] is not None:
            verify_startup(root, record["previous"], lock)
            launcher(root)
        write_json(root / "state/previous.json", {**record, "restored": True})
        pending.unlink()
    return {"code": "OK", "release": record["previous"], "preservedState": str(failed),
            "warning": "Recovery restores the backup time. Later site changes are not in the active profile."}
