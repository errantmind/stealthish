"""Read and verify a selected local release. No download or activation code."""
from dataclasses import dataclass
import hashlib
from importlib.metadata import version
import json
from pathlib import Path, PurePosixPath
import re
import sys

from .errors import StartupError

from .host import ENV_PYTHON, NODE, RENDERING, WINDOWS, target_key, windows_distribution

VERSION = "0.1.0.dev17"
DRIVER_VERSION = "1.64.4"
DEPENDENCIES = {
    "patchright": DRIVER_VERSION, "greenlet": "3.5.6", "pyee": "14.0.0", "typing-extensions": "4.16.0",
    "trafilatura": "2.3.1", "babel": "2.18.0", "certifi": "2026.10.23", "charset-normalizer": "3.5.2",
    "courlan": "1.4.0", "dateparser": "1.5.0", "htmldate": "1.11.0", "justext": "3.0.2",
    "lxml": "6.1.3", "lxml-html-clean": "0.4.6", "python-dateutil": "4.0.0", "pytz": "2026.6",
    "regex": "2026.11.9", "tld": "0.13.2", "tzdata": "2026.6", "tzlocal": "5.4.5", "urllib3": "2.8.0",
}
BROWSER_VERSION = "156.0.8078.79"
STORE_ID = 'ddkjiahejlhfcafbddmgiahcphecmpfh'
STORE_URL = 'https://clients2.google.com/service/update2/crx'
STORE = {'id': STORE_ID, 'updateUrl': STORE_URL, 'provider': 'store'}


def digest(path: Path) -> str:
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def child(root: Path, name: str) -> Path:
    if not isinstance(name, str) or "\\" in name or ":" in name:
        raise StartupError("RELEASE_INVALID")
    parts = PurePosixPath(name)
    if parts.is_absolute() or not parts.parts or any(x in {".", ".."} for x in parts.parts):
        raise StartupError("RELEASE_INVALID")
    path = root / name
    if not path.resolve().is_relative_to(root.resolve()) or any(
        item.is_symlink() for item in [path, *path.parents] if item != root.parent
    ):
        raise StartupError("RELEASE_INVALID")
    return path


def verify_files(root: Path, files: dict, *, allow_metadata=False, ignore_bytecode=False):
    if not isinstance(files, dict) or not files:
        raise StartupError("RELEASE_INVALID")
    for name, expected in files.items():
        path = child(root, name)
        if not isinstance(expected, str) or not re.fullmatch(r"[a-f0-9]{64}", expected):
            raise StartupError("RELEASE_INVALID")
        if not path.is_file() or digest(path) != expected:
            raise StartupError("RELEASE_INVALID")
    actual = set()
    for path in root.rglob("*"):
        if ignore_bytecode and ("__pycache__" in path.parts or path.suffix == ".pyc"):
            continue
        if path.is_symlink():
            raise StartupError("RELEASE_INVALID")
        if path.is_file():
            name = path.relative_to(root).as_posix()
            if allow_metadata and name.startswith("_metadata/"):
                continue
            actual.add(name)
    if actual != set(files):
        raise StartupError("RELEASE_INVALID")


@dataclass(frozen=True)
class Release:
    root: Path
    metadata: dict

    @property
    def executable(self):
        return child(self.root / "browser", self.metadata["browserExecutable"])

    @property
    def node(self):
        return self.root / "driver" / NODE


def load_release(config, *, _maintenance=False, audit=False) -> Release:
    try:
        if not _maintenance and (config.data_dir / "state/maintenance-in-progress.json").exists():
            raise StartupError("MAINTENANCE_REQUIRED")
        root = child(config.data_dir / "releases", config.release)
        data = json.loads((root / "manifest.json").read_text(encoding="utf-8"))
        expected = {"schemaVersion", "release", "appVersion", "platform", "architecture",
                    "driverVersion", "browserVersion", "blocker", "browserExecutable",
                    "files", "runtimeFiles", "dependencyVersions", "provenance", "validation"}
        environment = {"environmentPath", "environmentFiles", "pythonVersion"}
        optional = {"automaticSetup"}
        if (set(data) - optional not in (expected, expected | environment)
                or data["schemaVersion"] != 1 or data["release"] != config.release):
            raise ValueError()
        if environment <= data.keys():
            if data["pythonVersion"] != sys.version.split()[0]:
                raise ValueError()
            site = child(root, data['environmentPath'])
            if not (site / 'stealthish/__main__.py').is_file() or not (root / 'env' / ENV_PYTHON).is_file():
                raise ValueError()
            if audit:
                verify_files(site, data['environmentFiles'], ignore_bytecode=True)
        if data["dependencyVersions"] != DEPENDENCIES or any(
            version(name) != expected for name, expected in DEPENDENCIES.items()
        ):
            raise ValueError()
        if (data["appVersion"] != VERSION or data["driverVersion"] != DRIVER_VERSION
                or version("patchright") != DRIVER_VERSION
                or data['blocker'] != STORE):
            raise ValueError()
        target_key()
        if data["platform"] != sys.platform or data["architecture"] != "x86_64" or config.rendering != RENDERING:
            raise StartupError("UNSUPPORTED_PLATFORM")
        browser = windows_distribution()["target"]["browser"] if WINDOWS else {"version": BROWSER_VERSION, "executable": "chrome"}
        if data["browserVersion"] != browser["version"] or data["browserExecutable"] != browser["executable"]:
            raise ValueError()
        if set(data["files"]) != {"browser", "driver"}:
            raise ValueError()
        if audit:
            for area, entries in data['files'].items():
                verify_files(root / area, entries)
            verify_files(Path(__file__).parent, data['runtimeFiles'], ignore_bytecode=True)
        for key in ("provenance", "validation"):
            if not isinstance(data[key], dict) or not data[key]:
                raise ValueError()
        release = Release(root, data)
        if not all(path.is_file() for path in (release.executable, release.node,
                root / 'driver/package/cli.js', root / 'driver/package/lib/coreBundle.js')):
            raise ValueError()
        return release
    except (ValueError, TypeError, KeyError, OSError):
        raise StartupError("RELEASE_INVALID") from None
