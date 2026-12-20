# Stealthish — native browser interface

A Rust executable and async Rust client for retail Chrome. One foreground backend owns one persistent profile, uses a private Patchright driver with native human-input timing, and checks uBlock Origin Lite before browsing. Installation includes private Node; it does not require Python or a system Node installation.

## Use with Pi

Use the [Pi browser extension](https://github.com/errantmind/pi-extensions/blob/master/extensions/internet-browser/README.md). At backend startup Pi selects the newest published release, including prereleases. It checks the manifest and host executable against GitHub’s asset digests, runs `ensure`, and sends requests over stdin. The adapter requires a native release. A missing target or bad download stops setup; Pi does not fall back to an earlier release.

For an unpublished native release, set `PI_STEALTHISH_NATIVE_MANIFEST` to the absolute path of **your own trusted local build** and `PI_STEALTHISH_DATA_DIR` to a separate absolute data directory before starting Pi. This opts in to that local build instead of GitHub. Unset both to return to normal release selection.

## Use without Pi

Download the executable for your platform. On Linux, use x86-64 with glibc **2.31 or newer** and Chrome’s system libraries. Make the executable runnable. Run `stealthish ensure`, then `stealthish run`. On Windows, the program is `stealthish.exe`. `--data-dir ABSOLUTE_PATH` selects a private data root; otherwise Linux uses `${XDG_DATA_HOME:-$HOME/.local/share}/stealthish` and Windows uses `%LOCALAPPDATA%\Stealthish`. Do not run as Administrator or root.

Send one JSON line at a time and read the reply before sending the next:

```json
{"schemaVersion":1,"id":"1","operation":"navigate","params":{"url":"https://doc.rust-lang.org/book/"}}
{"schemaVersion":1,"id":"2","operation":"extract","params":{"maxChars":2000}}
{"schemaVersion":1,"id":"3","operation":"close","params":{}}
```

Other operations: `snapshot`, `interact`, `tabs`, `screenshot`, `search`, `restart`, `session_status`. Snapshots have optional boxes and opaque references. Screenshots may be cropped; ordinary visual input consumes its image ID. Extraction reads only the loaded page. Text and image artifacts stay under `artifacts/`. Kagi is the default of six supported search engines. Sign-in forms use ordinary `interact` actions. `data.authentication` describes a sign-in page or dialog (`required`) or an optional form (`form-present`). Neither pauses browsing. Explicit `run --headed` permits manual access and blocks automated inspection and input.

An HTTP 401 (`AUTH_REQUIRED`) and `CONSENT_REQUIRED` apply to the document, not every page on its host. Denial, verification, and HTTP 429 have separate outcomes. `retryAfterSeconds` reports the remaining server delay. For an explicit user recheck, send `resume` with the original `tabId` and `confirmed: true`. An open tab is inspected without navigation or input. If the original tab has closed, confirmation releases its remaining restriction without opening a page. An active `Retry-After` cannot be cleared this way.

Verification encounters are bounded. An automatic check gets one passive wait of up to ten seconds. A remaining check returns `data.challenge`, its encounter ID, and a viewport image. Only `allowInput` permits input; include `verificationId` and the current `imageId`. `allowWait` permits passive waiting only. Each action consumes its image and returns another. The default encounter limit is 40 actions or 300 seconds, shared across calls and rounds. Expiry, failure, consent, sign-in and access denial do not authorize more verification input. Search continuation reads the current page without resubmitting. Frame changes invalidate earlier references and images.

`extract` returns `data.text`, `data.format` (`markdown` or `text`) and `data.method`. Structured pages use compact Markdown with headings, links, code fences, tables and explicit callout labels. The browser includes visible content from open shadow roots and assigned slots. Plain text and publisher Markdown retain their line breaks. Other articles use Trafilatura. If conversion falls back to filtered text, the reply includes `data.fallbackReason` and a warning. Raw HTML (`includeHtml`) is separate and does not include shadow roots.

Use `saveOnTruncation: true` to save the complete extraction as a private `.md` or `.txt` file when it exceeds `maxChars`. `data.artifact.path` identifies that file; search its headings to read a section without fetching the page again. Use a viewport screenshot for diagrams and content missing from the document.

A completed driver timeout preserves the session. An interrupted operation whose completion is unknown closes it. The navigation budget uses `timeoutMs` or the configured `navigation_timeout`, plus 30 seconds for result collection. `session_status` reports these budgets in milliseconds. Search replies distinguish `truncation.sourceTruncated` (collection limits) from the returned text limit.

Read operations update tab recency without changing selection. Popup limits apply as popups arrive; LRU eviction preserves the selected and currently inspected pages. `session_status` and `tabs list` include `sitePauses`, with the original tab ID, host, reason, open/closed state and remaining server delay. Closing a tab does not release a restriction.

Completed downloads go to private `artifacts/<id>.download` files. Limits: 32 MiB per saved file, 60 seconds per transfer, eight transfers or uncollected receipts. A receipt includes the saved path, size, suggested name and originating `tabId` when registered. The suggested name never selects a local path. Clicks do not wait for completion. A direct attachment navigation allows 150 ms for a receipt. If `data.pendingDownloads` is nonzero, keep the session open and use `tabs list` to collect `data.downloads` across tabs, including closed ones. `session_status` does not consume receipts. Manual access returns no file metadata.

Off-screen clicks and field entry first use native wheel input, with a five-second allowance across enclosing frames. Long documents and clipped containers retain the driver's visibility fallback. The driver still checks the target and hit position before input. Visual dragging is not currently exposed.

The async Rust API is `BrowserSession::open(&data_dir).await`, `execute(operation, &params).await`, and `close().await`. It uses the same selected native CLI and ownership lock as Pi. Use `BrowserSession::open_with_mode(&data_dir, BrowserMode::Manual)` for explicit manual access. If an operation is interrupted, close the session; do not replay uncertain input. The dev17 Python import API is not present.

## Installations and updates

`ensure` downloads the pinned Patchright core, private Node and official Chrome. Chrome installs and updates the Store edition of uBlock Origin Lite. On Windows only, fresh setup can use Chrome's per-executable `initial_preferences`. No registry writes or first-run reset on an existing profile. Startup checks the actual Store registration and filtering using a short-lived local HTTP page.

`status` reports the selected release without opening Chrome. `prepare --release ID` and `activate --release ID` separate download from activation. Activation keeps the previous release, closed profile, settings and launcher. The new profile copy excludes regenerable caches. `recover --accept-data-loss` restores the matching previous state and retains post-update data separately.

After successful activation, up to eight superseded automatic native releases and their backups are retired. To retain an older pair, put a `.keep` file in its `releases/<id>/` or `recovery/<id>/` directory before updating. The selected release, current rollback pair, post-update archives, manually named releases, legacy installations and user artifacts are excluded. Reusing an installation does not run cleanup.

`prepare`, `activate`, `recover`, and the running browser share one exclusive lock per data directory. `status` can read the selected installation while another release is being staged. Wait for activation or recovery to finish if you need a consistent status report; those commands replace the files it reads.

## Build

`rust-toolchain.toml` pins Rust 1.100.1. With rustup, build the CLI from this checkout with `cargo build --locked --release --bin stealthish`. The checkout’s Cargo config disables the driver dependency’s build-time download. If you depend on the Rust library from another project, set `PLAYWRIGHT_SKIP_DRIVER_DOWNLOAD=1` for that build. `ensure` supplies the runtime driver. For a Linux release, use the pinned GNU build environment rather than linking to the developer’s libc. The build helper uses rootless Podman or Docker; neither is needed to install or run Stealthish. Package both targets from the same source version:

```sh
./tools/build-linux-release
cargo build --locked --release --bin stealthish --target x86_64-pc-windows-gnu
cargo run --locked --release --features packaging --bin package-release -- \
  target/linux-release/x86_64-unknown-linux-gnu/release/stealthish \
  target/x86_64-pc-windows-gnu/release/stealthish.exe dist
```

The Windows GNU linker writes a zero PE timestamp through `.cargo/config.toml`. The packer rejects a nonzero COFF timestamp. Rebuild with the same compiler and linker; no original build time is required.

The Linux CLI links its Rust dependencies statically and uses the system GNU loader and runtime. The packer checks the executable’s shared dependencies and required ABI versions before writing the manifest. A newer builder is acceptable if its output meets the same floor. The pinned Node and Chrome executables also use system libraries. Cross-build tools are for publishers only. Packaging does not publish. Before release, check both retail pins against [Google’s desktop security updates](https://chromereleases.googleblog.com/search/label/Stable%20updates). When Chrome or the driver changes, verify that an embedded origin cannot read the same origin’s storage under a different top-level site.

See [DESIGN.md](DESIGN.md). The complete Python source, original driver adaptations, and detector runners remain available at [v0.1.0.dev17](https://github.com/errantmind/stealthish/tree/v0.1.0.dev17). Each measurement applies to its recorded executable and driver versions.
