# Design

Stealthish is a foreground CLI and async Python browser API for local AI workflows. Pi calls it through private pipes. Practical concealment and useful browsing are the priorities. References under `docs/` are local records, excluded from Git.

## Boundaries

- Headless by default. Explicit headed access permits manual use; automation stops until the user returns control. No automatic headed fallback, virtual display, login command, or credential subsystem.
- One persistent profile per computer, one foreground owner, one active operation. Conflicts return `PROFILE_BUSY` or `SESSION_BUSY`. Pi owns its queue outside the product; no shared browser service or network control port.
- Stealthish is the only backend. Existing legacy runtimes and profiles remain separate; there is no fallback or automatic credential migration.
- Automatic verification permits one passive wait of up to 10 seconds. An interactive check suspends normal browsing but exposes its image and an encounter-scoped native-input path. The agent can complete image grids through screenshot → input → screenshot turns. Consent, denied access, and exhausted budgets require user action. Optional login forms do not block reading. A confirmed sign-in requirement pauses its document, not the hostname; inspection and navigation to public pages remain available. Credentials require user input. No challenge reload, query replay, or automatic headed fallback. Unrelated sites may continue.

## Browser policy

Prefer published builds; browser-source changes require a separate decision. Preserve coherent Chrome identity, real GPU use where supported, platform-specific rendering, native storage partitioning, reviewed driver changes, `careful` input, the ARIA handle bridge, and key-release repair. Do not introduce rotating identities or page getter replacements merely to satisfy detectors.

Use uBlock Origin or uBlock Origin Lite; the current release uses Lite. Load verified files from a stable path; check settings and effective filtering without silent resets or disabling protection. Exact settings, rejected approaches, and limits belong in `docs/concealment.md`.

## Installation and maintenance

At backend startup, the extension discovers the most recently published Stealthish release, including prereleases, and verifies the manifest and wheel against GitHub's asset digests. The manifest pins uv, Python, dependencies, and the browser. It selects uBlock Origin Lite by its Chrome Web Store ID and update URL. Chrome manages the blocker version. Setup verifies the enabled Store registration, settings, and filtering before browsing. Repair uses a separate release directory. Activation retains exclusive ownership and matching profile recovery.

Running sessions retain their release until restart. Components have no independent latest-version lookup; there is no background updater or checkout fallback. Release discovery and setup failures stop startup without silently selecting an older release. See `docs/automatic-setup-plan.md`, `docs/publishing.md`, and `docs/manual-updates.md`.

The release manifest lists supported OS/architecture combinations. Each platform needs native acquisition, lifecycle, rendering, and detector validation.

## Data and validation

Use the host connection without proxies. Keep profiles, credentials, input text, tokens, and raw artifacts outside Git and normal logs. Manual access blocks automated observation and input. Viewport/crop images use CSS-pixel capture and carry one-use coordinate mappings; full-page images are observation-only. Pi receives images directly in tool results. The existing model selects actions; no solver service or extra model is required.

Retain only browser-level bot-detection integration suites. Normal workflows use real sites through the actual product—not fake Kagi, search APIs, substitute browsers, unit suites, or general fault-injection fixtures. Detector runs require verified network-namespace isolation and disabled BotD monitoring. Interception alone is insufficient. Keep detector rules unchanged; missing checks are not passes, and favorable random input must not be selected.

Preserve measured findings, rejected approaches, and compact evidence. Deleted raw-run limits are documented. Archives are not runtime dependencies; do not restore obsolete tests as requirements. See `docs/detector-checks.md`.

## Repository responsibilities

- `src/stealthish/`: shipped product. `src/stealthish_lab/`, `fixtures/`, and detector tools: unshipped integration support. `distribution/`: publication inputs.
- `docs/HANDOFF.md` records current state; `docs/roadmap.md` records remaining work. This document contains stable design decisions.

Local references: `docs/runtime-architecture.md` for modules, `docs/product-spec.md` for contracts, and `docs/pi-browser.md` / `docs/operating.md` for operation.
