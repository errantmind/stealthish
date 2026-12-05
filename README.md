# Stealthish

A stealthy browser interface for local Agents. I built this for myself as an alternative to Cloakbrowser after it went paid as a replacement. I integrate it into Pi Agent using a separate extension. The interface is simple enough for it to be used or integrated into any Agent Harness.

A foreground browser CLI and async Python API for local AI workflows: headless by default, persistent sign-ins, careful native input, and uBlock Origin Lite. Pi uses private pipes and its existing ownership queue—not a shared browser service.

## Install and use

At each backend startup, a Pi Agent extension discovers the most recently published Stealthish release, including prereleases. It verifies the manifest and wheel against GitHub's asset digests, then acquires or reuses that release's pinned uv, managed Python, dependencies, private Chrome, and uBlock Origin Lite. No version pin in Pi, separate clone, system Python, PATH edit, or setup command is required. Updates preserve profile backups and side-by-side repair. Running sessions keep their release until restart. Lookup or setup failures are reported without selecting an older release.

The release manifest selects Linux x86-64 (glibc 2.31+, native browser libraries, Vulkan) or native Windows 11 x64 (build 22000+, native Chrome graphics). Windows uses `%LOCALAPPDATA%\Stealthish`. Both platforms use private retail Chrome and the official Chrome Web Store edition of uBlock Origin Lite. Linux registers it beside the private executable. Windows setup writes `initial_preferences` beside its private `chrome.exe`. In a new profile, it uses Chrome’s first-run Store installer if policy permits the extension. It reuses an existing or policy-provisioned installation. It never forces first run on an existing profile or enables a user-disabled or policy-disabled extension. The installer does not require elevation or write Windows registry or Chrome policy settings. It verifies actual filtering before browsing. macOS is not a release target.

All nine Pi tools and `/browser` controls remain. Explicit headed access permits sign-in while automation is blocked. Existing profiles are not imported automatically. See the [Pi browser guide](https://github.com/errantmind/pi-extensions/blob/master/extensions/internet-browser/README.md) for setup and controls.

## Standalone use

To use a prepared installation without Pi, start its foreground launcher:

| Host | Command |
| --- | --- |
| Linux | `"${XDG_DATA_HOME:-$HOME/.local/share}/stealthish/stealthish" run` |
| Windows (PowerShell) | `& "$env:LOCALAPPDATA\Stealthish\stealthish.cmd" run` |

Send one JSON line per request and read its reply before sending the next. For example:

```json
{"schemaVersion":1,"id":"1","operation":"navigate","params":{"url":"https://docs.python.org/3/library/pathlib.html"}}
{"schemaVersion":1,"id":"2","operation":"extract","params":{"maxChars":2000}}
{"schemaVersion":1,"id":"3","operation":"close","params":{}}
```

For a standalone installation from a tagged checkout with uv, run `uv sync --frozen --no-editable`, then `uv run --no-sync stealthish prepare --release local-1` and `uv run --no-sync stealthish activate --release local-1`. Use a new release ID for each update. Keep the environment's base Python installed. `status` audits the selected release. `recover --accept-data-loss` restores the previous runtime and its matching profile; later sign-ins will not be active.

## Evidence

Packaged Linux builds were compared with controls using six local detector suites. These results cover the exercised checks; site acceptance and Windows detector behavior are separate observations.

## Reference

- [Design](DESIGN.md).
- [Published releases](https://github.com/errantmind/stealthish/releases).
- [Pi extension](https://github.com/errantmind/pi-extensions/tree/master/extensions/internet-browser).

Detailed documentation and experiment records remain local in ignored `docs/` and `evidence/` directories.

`src/stealthish/` ships. Detector support in `src/stealthish_lab/` and `fixtures/` does not. `distribution/` and `tools/build_release.py` define releases. Profiles, binaries, environments, backups, and raw artifacts stay outside Git. Only detector integration tests are retained; ordinary workflow checks use real sites.
