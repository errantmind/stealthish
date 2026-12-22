# Stealthish — native browser interface

A Rust executable and async Rust client for retail Chrome. One foreground backend owns one persistent profile, uses a private Patchright driver with native human-input timing, and checks uBlock Origin Lite before browsing. Installation includes private Node; it does not require Python or a system Node installation.

## Use with Pi

Use the [Pi browser extension](https://github.com/errantmind/pi-extensions/blob/master/extensions/internet-browser/README.md). At backend startup Pi selects the newest published release, including prereleases. It checks the manifest and host executable against GitHub’s asset digests, runs `ensure`, and sends requests over stdin. The current adapter requires `capabilities.piAdapter: 2` (v0.3.0-alpha.1). Deploy the adapter and runtime together. If release discovery is offline, Pi can reuse the verified active installation. A bad download is not a reason to downgrade.

For an unpublished native release, set `PI_STEALTHISH_NATIVE_MANIFEST` to the absolute path of **your own trusted local build** and `PI_STEALTHISH_DATA_DIR` to a separate absolute data directory before starting Pi. This opts in to that local build instead of GitHub. Unset both to return to normal release selection.

## Use without Pi

Download the executable listed for your host in the release manifest. Run `stealthish ensure`, then `stealthish run` as your normal user. The Windows program is `stealthish.exe`. On Unix, make the executable runnable. `--data-dir ABSOLUTE_PATH` overrides the private data root.

| Release target | Host | Default data root |
|---|---|---|
| `linux-x64` | x86-64, glibc 2.31+ and Chrome’s system libraries | `${XDG_DATA_HOME:-$HOME/.local/share}/stealthish` |
| `win32-x64` | Native Windows 11 x64 | `%LOCALAPPDATA%\Stealthish` |
| `darwin-arm64` | Apple Silicon, macOS 15+ (candidate) | `~/Library/Application Support/Stealthish` |

Mac support requires a release with a `darwin-arm64` asset. Intel Macs and Pi running under Rosetta are not supported.

Send one JSON line at a time and read the reply before sending the next:

```json
{"schemaVersion":1,"id":"1","operation":"navigate","params":{"url":"https://doc.rust-lang.org/book/"}}
{"schemaVersion":1,"id":"2","operation":"extract","params":{"maxChars":2000}}
{"schemaVersion":1,"id":"3","operation":"close","params":{}}
```

Other operations: `snapshot`, `interact`, `tabs`, `screenshot`, `search`, `restart`, `session_status`. Snapshots have optional boxes and opaque references. Screenshots may be cropped; ordinary visual input consumes its image ID. Extraction reads only the loaded page. Text and image artifacts stay under `artifacts/`. Kagi is the default of six supported search engines. Sign-in forms use ordinary `interact` actions. `data.authentication` describes a sign-in page or dialog (`required`) or an optional form (`form-present`). Neither pauses browsing. Explicit `run --headed` permits manual access and blocks automated inspection and input.

An HTTP 401 (`AUTH_REQUIRED`) and a consent prompt (`CONSENT_REQUIRED`) apply to the document, not every page on its host. A 401 alone does not establish that a sign-in form exists. A consent prompt can appear alongside readable content. Inspect the current tab; do not resubmit the request or choose consent for the user. Denial, verification, and HTTP 429 have separate outcomes. `retryAfterSeconds` reports the remaining server delay. For an explicit user recheck, send `resume` with the original `tabId` and `confirmed: true`. An open tab is inspected without navigation or input. If the original tab has closed, confirmation releases its remaining restriction without opening a page. An active `Retry-After` cannot be cleared this way.

Verification encounters are bounded. An automatic check gets one passive wait of up to ten seconds. A remaining check returns `data.challenge`, its encounter ID, and a viewport image. Only `allowInput` permits input; include `verificationId` and the current `imageId`. `allowWait` permits passive waiting only. Each action consumes its image and returns another. The default encounter limit is 40 actions or 300 seconds, shared across calls and rounds. Expiry, failure, consent, sign-in and access denial do not authorize more verification input. Search continuation reads the current page without resubmitting. Frame changes invalidate earlier references and images.

### Choose what to read

The CLI and Rust client separate actions from observations. Send `navigate` or `interact` once, then choose the next read. Pi combines these calls when you specify a follow-up view.

| Operation | `params.view` | Result |
|---|---|---|
| `screenshot` | `visual` | Current viewport image plus `data.image.page`: CSS dimensions, root scroll position and extent, up to eight visible scroll regions, structure counts and short heading lists. Omit `view` for a plain image, `clip` or `fullPage`. |
| `snapshot` | `snapshot` (default), `controls` | ARIA tree or control lines, with current references and optional `boxes`. |
| `snapshot` | `outline`, `find` | `data.index.entries` in document order. `find` takes a literal case-insensitive `query`. Pass `nextOffset` as `offset` for another 64 entries. A semantic `ref` restricts the read to a node or heading branch. |
| `extract` | `document` (default) | Markdown from the loaded content. Plain text and publisher Markdown preserve line breaks. |
| `extract` | `section`, `element` | Read only the specified `ref`. A section runs to the next heading of equal or higher rank within the enclosing article or landmark. It can span sibling containers. |

Semantic reads traverse visible content, assigned slots and open shadow roots of the top document. `incomplete` describes coverage, not page readiness. An index can report `limit` with partial counts and matches. `nextOffset` pages through collected entries only. ARIA stops at a complete line and sets `truncation.sourceTruncated` if collection reaches a limit. Zero headings is valid. Use ARIA or the viewport for frames and controls. No read opens collapsed controls or scrolls to collect content.

`controls` and `snapshot` include loaded frames, current field values, read-only and disabled states, and dropdown options. They omit password and recognized authentication-code values. Frame descendants have frame-local boxes; use their references for input. A frame with no returned contents is marked explicitly.

The runtime brings the target tab to the foreground before input or image capture, even if the session already lists it as selected. Screenshots capture the current rendering without waiting for web fonts. A screenshot of another tab does not change the session selection. Text reads and passive waits do not activate tabs. The driver stops retrying target lookup and actionability checks after five seconds (`TARGET_NOT_READY`). This retry limit does not interrupt input in progress or extend a shorter action deadline.

A native option without a separate click target returns `NATIVE_OPTION`. Use the dropdown or associated input instead. Visible listbox rows remain clickable. A targeted key press focuses a native dropdown without clicking it. `[expanded=false]` means the menu is closed. After an explicit click, `[expanded]` means the menu is open: `[selected]` still describes the committed option, not a pending highlight. Use Enter to confirm or Escape to dismiss.

Read-only requests can share one document observation. A new ARIA view replaces ARIA references, and a new screenshot replaces the image. Actions, navigation and frame changes invalidate the old observation. Use a scroll region’s `ref` with `interact` and `action: "scroll"` to direct wheel input.

`extract` returns `data.text`, `data.format` and `data.method`. A filtered-text fallback includes `data.fallbackReason` and a warning. Use `saveOnTruncation: true` to retain the complete `.md` or `.txt` file at `data.artifact.path` when `maxChars` cuts the response. `includeHtml` saves the whole page’s raw HTML separately, not the selected section or shadow roots.

### Session behavior

Default URL navigation waits for `DOMContentLoaded`, then uses at most three seconds of the remaining navigation budget. `data.readiness.state` reports `quiet`, `replaced` or `unsettled`. Quiet means the document reached `complete` and 500 ms passed without changes to text or child nodes or a resource finishing. It does not guarantee that an app has all its data. A 401 gets one passive recheck for a replacement document. Observe the current tab again if needed. Explicit `waitUntil` skips the extra wait. Search uses its own result checks.

A completed driver timeout preserves the session. `waitAfterMs` is separate from the action deadline. An interrupted action with no driver acknowledgement closes the session. Operation errors report `effect`, `data.sessionPreserved` and, when available, `data.tabId`. Never replay uncertain input. The navigation budget uses `timeoutMs` or the configured `navigation_timeout`, plus 30 seconds for result collection. `session_status` reports these budgets in milliseconds. Search replies distinguish `truncation.sourceTruncated` (collection limits) from the returned text limit.

A page-state check or target lookup has a five-second limit. Extraction, snapshot collection and screenshot capture each have a ten-second limit. A passive observation has a 15-second total budget, including checks, validation and retries but excluding any requested delay. These limits do not shorten native input or navigation. On a deadline failure, `data.phase` identifies the failed step. No per-step log is written.

Titles are optional: the runtime allows 250 ms per tab and one second total for a listing. If a title is unavailable, its field stays empty. Session status does not query page titles.

Read operations update tab recency without changing selection. Popup limits apply as popups arrive; LRU eviction preserves the selected and currently inspected pages. If popup initialization fails, the driver closes that window and reports a warning after closure. Other tabs stay available. Do not repeat the opening action automatically. `session_status` and `tabs list` include `sitePauses`, with the original tab ID, host, reason, open/closed state and remaining server delay. Closing a tab does not release a restriction.

Completed downloads go to private `artifacts/<id>.download` files. Limits: 32 MiB per saved file, 60 seconds per transfer, eight transfers or uncollected receipts. A receipt includes the saved path, size, suggested name and originating `tabId` when registered. The suggested name never selects a local path. Clicks do not wait for completion. A direct attachment navigation allows 150 ms for a receipt. If `data.pendingDownloads` is nonzero, keep the session open and use `tabs list` to collect `data.downloads` across tabs, including closed ones. `session_status` does not consume receipts. Manual access returns no file metadata.

Off-screen clicks and field entry first use native wheel input, with a five-second allowance across enclosing frames. Long documents and clipped containers retain the driver's visibility fallback. The driver still checks the target and hit position before input. Visual dragging is not currently exposed.

The async Rust API is `BrowserSession::open(&data_dir).await`, `execute(operation, &params).await`, and `close().await`. It uses the same selected native CLI and ownership lock as Pi. Use `BrowserSession::open_with_mode(&data_dir, BrowserMode::Manual)` for explicit manual access. If an operation is interrupted, close the session; do not replay uncertain input. The dev17 Python import API is not present.

## Installations and updates

`ensure` downloads the pinned Patchright core, private Node and official retail Chrome. Chrome installs and updates the Store edition of uBlock Origin Lite. Windows uses `initial_preferences` beside the private executable for first installation. No registry edits or first-run reset on an existing profile. Startup checks the actual Store registration and filtering using a short-lived local HTTP page.

On Apple Silicon, setup mounts a verified version-specific DMG read-only, copies the application bundle and checks Google's signature, version and ARM64 support. It registers the Store ID in `profile/External Extensions` for a new profile, without changing the signed bundle or Chrome policy. Persistent Chrome uses the macOS Keychain. Keep profiles on the computer and account that created them.

`status` reports the selected release without opening Chrome. `prepare --release ID` and `activate --release ID` separate download from activation. Activation keeps the previous release, closed profile, settings and launcher. The new profile copy excludes regenerable caches. `recover --accept-data-loss` restores the matching previous state and retains post-update data separately.

After successful activation, up to eight superseded automatic native releases and their backups are retired. To retain an older pair, put a `.keep` file in its `releases/<id>/` or `recovery/<id>/` directory before updating. The selected release, current rollback pair, post-update archives, manually named releases, legacy installations and user artifacts are excluded. Reusing an installation does not run cleanup.

`prepare`, `activate`, `recover`, and the running browser share one exclusive lock per data directory. `status` can read the selected installation while another release is being staged. Wait for activation or recovery to finish if you need a consistent status report; those commands replace the files it reads.

## Build

`rust-toolchain.toml` pins Rust 1.100.1. With rustup, build the CLI from this checkout with `cargo build --locked --release --bin stealthish`. The checkout’s Cargo config disables the driver dependency’s build-time download. If you depend on the Rust library from another project, set `PLAYWRIGHT_SKIP_DRIVER_DOWNLOAD=1` for that build. `ensure` supplies the runtime driver. For a Linux release, use the pinned GNU build environment rather than linking to the developer’s libc. The build helper uses rootless Podman or Docker; neither is needed to install or run Stealthish. Package the targets from one commit. For a Linux and Windows build:

```sh
./tools/build-linux-release
cargo build --locked --release --bin stealthish --target x86_64-pc-windows-gnu
cargo run --locked --release --features packaging --bin package-release -- \
  target/linux-release/x86_64-unknown-linux-gnu/release/stealthish \
  target/x86_64-pc-windows-gnu/release/stealthish.exe dist
```

For Apple Silicon, dispatch [Apple Silicon candidate](.github/workflows/macos.yml) at the intended commit. On a Mac, the equivalent build command is `cargo build --locked --release --target aarch64-apple-darwin --bin stealthish`. The deployment target is macOS 15.0. The workflow verifies the signature produced by Apple's linker and uses the unchanged executable for installation and reopen on macOS 15 and 26. No Apple account or separate signing step is needed for the build. It uploads the executable and checksum without publishing them.

Pass the verified Mac executable **between the Windows executable and the output directory**. The packer checks the Mach-O architecture, deployment target and signature structure, then hashes the final bytes. The linker signature does not identify a publisher or provide Apple notarization. Chrome retains Google's signature.

The Windows GNU linker writes a zero PE timestamp through `.cargo/config.toml`. The packer rejects a nonzero COFF timestamp. Rebuild with the same compiler and linker; no original build time is required.

The Linux CLI links its Rust dependencies statically and uses the system GNU loader and runtime. The packer checks the executable’s shared dependencies and required ABI versions before writing the manifest. A newer builder is acceptable if its output meets the same floor. The pinned Node and Chrome executables also use system libraries. Cross-build tools are for publishers only. Packaging does not publish. Before release, check the selected retail pins against [Google’s desktop security updates](https://chromereleases.googleblog.com/search/label/Stable%20updates). When Chrome or the driver changes, verify that an embedded origin cannot read the same origin’s storage under a different top-level site.

See [DESIGN.md](DESIGN.md). The complete Python source, original driver adaptations, and detector runners remain available at [v0.1.0.dev17](https://github.com/errantmind/stealthish/tree/v0.1.0.dev17). Each measurement applies to its recorded executable and driver versions.
