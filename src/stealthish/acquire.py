"""Acquire private retail Chrome. Chrome installs its own signed Store package."""
import io
import json
import os
from pathlib import Path
import shutil
import tarfile
import time
import urllib.request
import uuid

from .errors import StartupError
from .ownership import private_directory
from .release import BROWSER_VERSION, STORE, STORE_ID, STORE_URL, child, digest

BROWSER_NAME = f"google-chrome-stable_{BROWSER_VERSION}-1_amd64.deb"
BROWSER_URL = "https://dl.google.com/linux/chrome/deb/pool/main/g/google-chrome-stable/" + BROWSER_NAME
BROWSER_SHA256 = "be1a1e161419f5c8272432f6860912550d8e29985e925913fa800493a0d0c955"


def download(directory, name, url, expected, *, limit=500_000_000):
    private_directory(directory)
    target = child(directory, name)
    if target.exists():
        if digest(target) == expected:
            return target
        # Retain an invalid cache object; never use it as an executable.
        target.rename(target.with_name(target.name + ".invalid-" + uuid.uuid4().hex[:8]))
    temporary = target.with_name(target.name + "." + uuid.uuid4().hex + ".part")
    deadline = time.monotonic() + 600
    try:
        with urllib.request.urlopen(url, timeout=60) as source, temporary.open("xb") as out:
            if not source.url.startswith("https://"):
                raise StartupError("ACQUISITION_FAILED")
            size = 0
            while data := source.read(1024 * 1024):
                size += len(data)
                if size > limit or time.monotonic() > deadline:
                    raise StartupError("ACQUISITION_FAILED")
                out.write(data)
        temporary.chmod(0o600)
        if digest(temporary) != expected:
            raise StartupError("ACQUISITION_FAILED")
        temporary.replace(target)
    except BaseException:
        temporary.unlink(missing_ok=True)
        raise
    return target


def unpack_browser(archive: Path, target: Path):
    # Read only the Debian data member; do not execute package installation scripts.
    with archive.open("rb") as source:
        if source.read(8) != b"!<arch>\n":
            raise StartupError("ACQUISITION_FAILED")
        while header := source.read(60):
            if len(header) != 60 or header[58:] != b"`\n":
                raise StartupError("ACQUISITION_FAILED")
            size = int(header[48:58])
            if not 0 < size <= 500_000_000:
                raise StartupError("ACQUISITION_FAILED")
            name = header[:16].decode("ascii").strip().rstrip("/")
            if name.startswith("data.tar"):
                payload = source.read(size)
                break
            source.seek(size + size % 2, 1)
        else:
            raise StartupError("ACQUISITION_FAILED")
    private_directory(target)
    prefix = "opt/google/chrome/"
    with tarfile.open(fileobj=io.BytesIO(payload), mode="r:*") as package:
        total = 0
        for item in package:
            name = item.name.removeprefix("./")
            if not name.startswith(prefix) or name == prefix:
                continue
            path = child(target, name[len(prefix):])
            if item.isdir():
                private_directory(path)
                continue
            if not item.isfile():
                raise StartupError("ACQUISITION_FAILED")
            total += item.size
            if total > 1_500_000_000:
                raise StartupError("ACQUISITION_FAILED")
            private_directory(path.parent)
            with package.extractfile(item) as source, path.open("xb") as out:
                shutil.copyfileobj(source, out)
            path.chmod(0o700 if item.mode & 0o111 else 0o600)
    if not (target / "chrome").is_file():
        raise StartupError("ACQUISITION_FAILED")


def register_linux_store(browser: Path):
    # This external-extension directory belongs only to this private executable.
    directory = browser / 'extensions'
    private_directory(directory)
    with (directory / (STORE_ID + '.json')).open('x', encoding='utf-8') as out:
        json.dump({'external_update_url': STORE_URL}, out)


def register_windows_store(browser: Path, executable: str):
    # Chrome reads this file at first run. Keep it inside the hashed release.
    path = child(browser, executable).with_name('initial_preferences')
    with path.open('x', encoding='utf-8') as out:
        json.dump({
            'initial_extensions': {'provider_name': 'Stealthish', 'list': [STORE_ID]},
            'distribution': {
                'skip_first_run_ui': True,
                'import_bookmarks': False, 'import_history': False, 'import_search_engine': False,
                'do_not_create_desktop_shortcut': True, 'do_not_create_quick_launch_shortcut': True,
                'do_not_create_taskbar_shortcut': True, 'suppress_first_run_default_browser_prompt': True,
            },
        }, out)


def acquire(downloads: Path, release: Path, *, browser_artifact=None):
    if browser_artifact is None:
        browser = download(downloads, BROWSER_NAME, BROWSER_URL, BROWSER_SHA256)
        unpack_browser(browser, release / "browser")
        register_linux_store(release / 'browser')
        provenance = {"url": BROWSER_URL, "sha256": BROWSER_SHA256,
                      "verification": "Official HTTPS distribution and pinned digest; no independent publisher signature."}
    else:
        from .windows_chrome import MAX_INSTALLER, unpack_retail
        if (os.name != "nt" or browser_artifact["type"] != "retail-pe-7z"
                or not browser_artifact["url"].startswith("https://dl.google.com/")
                or not 0 < browser_artifact["size"] <= MAX_INSTALLER):
            raise StartupError("ACQUISITION_FAILED")
        browser = download(downloads, "chrome-" + browser_artifact["sha256"] + ".exe",
                           browser_artifact["url"], browser_artifact["sha256"], limit=browser_artifact["size"])
        tar_program = Path(os.environ["SystemRoot"]) / "System32/tar.exe"
        unpack_retail(browser, release / "browser", browser_artifact, tar_program)
        register_windows_store(release / 'browser', browser_artifact['executable'])
        provenance = {"url": browser_artifact["url"], "sha256": browser_artifact["sha256"],
                      "verification": "Pinned installer and payload digests; valid Google Authenticode signatures."}
    return {'browser': provenance, 'blocker': STORE}
