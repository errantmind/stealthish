//! Prepare the private Patchright driver and validate Chrome's measured identity.
//! No page-level getter replacements and no user-supplied CDP interface.
use crate::data::*;
use serde_json::{Value, json};
use std::{fs, path::Path};

const CORE_SHA256: &str = "84aacb258ce8bb655f06f066c8e091dad29e2aa5eb68586e2fd747fcabd8f3cc";

pub fn prepare(driver: &Path) -> Result<()> {
    let core = driver.join("package/lib/coreBundle.js");
    if digest(&core, 16 * 1024 * 1024)?.as_str() != CORE_SHA256 {
        return Err(Fault("INCOMPATIBLE_DRIVER"));
    }
    let mut source = String::from_utf8(read_small(&core, 16 * 1024 * 1024)?)
        .map_err(|_| Fault("INCOMPATIBLE_DRIVER"))?;
    // Exact, version-checked changes at the existing driver's ownership points.
    // Do not attach a second controller to Chrome's target tree.
    const PATCHES: &[(&str, &str)] = &[
        // A zero depth means unlimited to the renderer. Do not reset the depth
        // budget at a frame boundary when requesting a bounded tree.
        (
            "    const frameRootSelector = `aria-ref=${ref}",
            "    if (childDepth !== void 0 && childDepth <= 0) return [];\n    const frameRootSelector = `aria-ref=${ref}",
        ),
        // Stop polling an unavailable input target without shortening the action
        // deadline. Preserve the driver's strict selector and frame checks.
        (
            "            if (performActionPreChecks) await this._page.performActionPreChecks(progress3);\n            const resolved = await progress3.race(this.selectors.resolveInjectedForSelector(target));",
            "            const inputTarget = require('./careful.cjs').checkTargetWait(progress3, NonRecoverableDOMError);\n            if (performActionPreChecks) await this._page.performActionPreChecks(progress3);\n            const resolved = await progress3.race(this.selectors.resolveInjectedForSelector(target));",
        ),
        (
            "          const result2 = await action(progress2, retry2);\n          ++retry2;",
            "          if (retry2) require('./careful.cjs').checkTargetWait(progress2, NonRecoverableDOMError);\n          const result2 = await action(progress2, retry2);\n          ++retry2;",
        ),
        // Check the actual node during strict resolution, before any pointer
        // or wheel input. Visible listbox rows and custom options remain usable.
        (
            "                (injected, { info, root, callId }) => {\n                  const elements = injected.querySelectorAll(info.parsed, root || document);",
            "                (injected, { info, root, callId, inputTarget }) => {\n                  const elements = injected.querySelectorAll(info.parsed, root || document);",
        ),
        (
            "                  const element4 = elements[0];\n                  let log3 = \"\";",
            r#"                  const element4 = elements[0];
                  if (inputTarget && elements.length === 1 && element4 instanceof HTMLOptionElement) {
                    const parent = element4.closest('select, datalist');
                    const picker = parent && (parent.localName === 'datalist' || (!parent.multiple && parent.size <= 1));
                    if (picker && !element4.getClientRects().length) throw injected.createStacklessError('NATIVE_OPTION');
                  }
                  let log3 = "";"#,
        ),
        (
            "                { info: resolved.info, root: resolved.scope, callId: progress3.metadata.id }",
            "                { info: resolved.info, root: resolved.scope, callId: progress3.metadata.id, inputTarget }",
        ),
        // Try native wheel input before the driver's existing clipping fallback.
        // Keep explicit scroll=none, actionability, hit testing and retry ownership.
        (
            "          if (scroll === \"none\")\n            return \"done\";\n          if (forceScrollOptions)",
            "          if (scroll === \"none\")\n            return \"done\";\n          try { await require('./careful.cjs').scroll(this, progress3); }\n          catch (error) {\n            if (this._frame.isNonRetriableError(error)) throw error;\n            throw new NonRecoverableDOMError(String(error.message ?? error));\n          }\n          if (forceScrollOptions)",
        ),
        // Resolve and check fields through the existing driver, but focus, clear
        // and enter text with native input. No page-visible value setter.
        (
            "      async _fill(progress2, value2, options, frameVisible, box) {",
            "      async _fill(progress2, value2, options, frameVisible, box) {\n        try { return await require('./careful.cjs').fill(this, progress2, value2, options, frameVisible, box); }\n        catch (error) {\n          if (this._frame.isNonRetriableError(error)) throw error;\n          throw new NonRecoverableDOMError(String(error.message ?? error));\n        }\n      }\n      async _stealthishNativeFill(progress2, value2, options, frameVisible, box) {",
        ),
        (
            "        const result2 = await this._focus(\n          progress2,\n          true\n          /* resetSelectionIfNotFocused */\n        );",
            "        const result2 = await require('./careful.cjs').focus(this, progress2, options, 'type');",
        ),
        (
            "          const result2 = await this._focus(\n            progress3,\n            true\n            /* resetSelectionIfNotFocused */\n          );",
            "          const result2 = await require('./careful.cjs').focus(this, progress3, options, 'press');",
        ),
        // Evaluating page data must not grant a user gesture. Keep that privilege
        // only for the exact internal setup pages already selected for main-world use.
        (
            "          awaitPromise: true,\n          userGesture: true",
            "          awaitPromise: true,\n          userGesture: require('./identity.cjs').mayActivate(utilityScript._context.frame?.url())",
        ),
        // A stopped, restored service-worker target can restart without Chrome's
        // wait-for-debugger hold. Drop its debug attachment, not its registration.
        // The next start gets a new held target and runs normal identity setup.
        // An update may destroy the session before our detach reply; a confirmed
        // closed session is not an identity failure. Live-session failures remain fatal.
        // Do not use session.detach(): it resumes the stopped target first.
        (
            "        session.on(\"Inspector.targetCrashed\", () => this.destroyExecutionContext(\"Service worker restarted\"));",
            "        session.on(\"Inspector.targetCrashed\", () => {\n          this.destroyExecutionContext(\"Service worker restarted\");\n          if (session._connection._stealthishIdentity) {\n            session._parentSession.send('Target.detachFromTarget', {sessionId: session._sessionId}).catch(() => {\n              if (!session._closed && !session._connection._closed) session._connection._stealthishIdentityErrors = Math.min(32, session._connection._stealthishIdentityErrors + 1);\n            });\n          }\n        });",
        ),
        (
            "      constructor(raw, page) {\n        this._pressedModifiers = /* @__PURE__ */ new Set();",
            "      constructor(raw, page) {\n        this._stealthishTyping = require('./careful.cjs').typingState();\n        this._pressedModifiers = /* @__PURE__ */ new Set();",
        ),
        (
            "      async type(progress2, text2, options) {\n        const delay = options && options.delay || void 0;",
            "      async type(progress2, text2, options) {\n        if (this._stealthishTyping) return require('./careful.cjs').type(this, progress2, text2, options);\n        const delay = options && options.delay || void 0;",
        ),
        (
            "      async press(progress2, key, options = {}) {\n        function split(keyString) {",
            "      async press(progress2, key, options = {}) {\n        return require('./careful.cjs').press(this, progress2, key, options);\n      }\n      async _stealthishOriginalPress(progress2, key, options = {}) {\n        function split(keyString) {",
        ),
        (
            "        await this._raw.wheel(progress2, this._x, this._y, this._buttons, this._keyboard._modifiers(), deltaX, deltaY);",
            "        await require('./careful.cjs').wheel(this, progress2, deltaX, deltaY);",
        ),
        (
            "        this._x = 0;\n        this._y = 0;\n        this._lastButton = \"none\";",
            "        this._stealthishPointer = require('./careful.cjs').state();\n        this._x = 0;\n        this._y = 0;\n        this._lastButton = \"none\";",
        ),
        (
            "      async move(progress2, x, y, options = {}) {\n        const { steps = 1 } = options;",
            "      async move(progress2, x, y, options = {}) {\n        if (options.steps === void 0) return require('./careful.cjs').move(this, progress2, x, y, options);\n        const { steps = 1 } = options;",
        ),
        // Travel before installing the target-only event interceptor. Intermediate
        // hover events legitimately pass over other elements. Keep the driver's
        // frame/element hit checks after travel and before the final action.
        (
            "        let hitTargetInterceptionHandle;\n        if (force) {",
            "        await this._page.mouse.move(progress2, point.x, point.y);\n        let hitTargetInterceptionHandle;\n        if (force) {",
        ),
        (
            "      async click(progress2, x, y, options = {}) {\n        const { delay = null, clickCount = 1, steps } = options;",
            "      async click(progress2, x, y, options = {}) {\n        if (this._stealthishPointer) return require('./careful.cjs').click(this, progress2, x, y, options);\n        const { delay = null, clickCount = 1, steps } = options;",
        ),
        (
            "        browser.options.headful = !version3.userAgent.includes(\"Headless\");",
            "        browser.options.headful = typeof options.headful === 'boolean' ? options.headful : !version3.userAgent.includes(\"Headless\");",
        ),
        (
            "      async send(method2, params2) {\n        if (this._crashed || this._closed",
            "      async send(method2, params2, stealthishInternal = false) {\n        if (this._crashed || this._closed",
        ),
        (
            "      async _send(method2, params2) {\n        return await this._session.send(method2, params2);\n      }",
            "      async _send(method2, params2) {\n        if (method2 === 'Stealthish.prepareIdentity') return require('./identity.cjs').select(params2);\n        if (method2 === 'Stealthish.identityStatus') return require('./identity.cjs').status(this._session._connection);\n        return await this._session.send(method2, params2);\n      }",
        ),
        (
            "        const id = this._connection._rawSend(this._sessionId, method2, params2);",
            "        params2 = await require('./identity.cjs').before(this, method2, params2, stealthishInternal);\n        const id = this._connection._rawSend(this._sessionId, method2, params2);",
        ),
        (
            "        const browser = new _CRBrowser(parent, connection, options);",
            "        require('./identity.cjs').connect(connection);\n        const browser = new _CRBrowser(parent, connection, options);",
        ),
        (
            "        const session = this._session.createChildSession(sessionId);\n        assert(targetInfo.browserContextId",
            "        const session = this._session.createChildSession(sessionId);\n        session._stealthishTargetType = targetInfo.type;\n        session._stealthishWaiting = waitingForDebugger;\n        if (targetInfo.type === 'page' && targetInfo.openerId) session._stealthishPopupId = targetInfo.targetId;\n        assert(targetInfo.browserContextId",
        ),
        // An opener may already have closed by the time the driver looks it up.
        // Keep the driver's parallel popup startup in that case, too.
        (
            "if (this._isMainFrame() && !this._crPage._opener) await Promise.all(promises2);",
            "if (this._isMainFrame() && !this._crPage._opener && !this._client._stealthishPopupId) await Promise.all(promises2);",
        ),
        (
            "        this._closed = true;\n        this._connection._sessions.delete(this._sessionId);",
            "        this._closed = true;\n        this._connection._sessions.delete(this._sessionId);\n        if (this._stealthishRejectedPopup) {\n          this._stealthishRejectedPopup = false;\n          --this._connection._stealthishClosingPopups;\n          this._connection._stealthishPopupClosed = true;\n        }",
        ),
        (
            "        const session = parentSession.createChildSession(event.sessionId);",
            "        const session = parentSession.createChildSession(event.sessionId);\n        if (event.targetInfo.type === 'worker' || event.targetInfo.type === 'iframe') session._stealthishTargetType = event.targetInfo.type;",
        ),
        (
            "        session.detach().catch(() => {\n        });\n      }\n      _onDetachedFromTarget(payload)",
            "        if (targetInfo.type === 'shared_worker' && this._connection._stealthishIdentity) {\n          session.send('Runtime.runIfWaitingForDebugger').catch(() => {});\n          return;\n        }\n        session.detach().catch(() => {\n        });\n      }\n      _onDetachedFromTarget(payload)",
        ),
    ];
    for (before, after) in PATCHES {
        if source.matches(before).count() != 1 {
            return Err(Fault("INCOMPATIBLE_DRIVER"));
        }
        source = source.replacen(before, after, 1);
    }
    // The driver embeds its utility-world renderer in a single-quoted JS string.
    // Add field state where the element is available, including in child frames.
    let anchor = "    const singleTextChild = ariaNode.children.length";
    if source.matches(anchor).count() != 1 {
        return Err(Fault("INCOMPATIBLE_DRIVER"));
    }
    let fields = serde_json::to_string(include_str!("pages/aria.js"))?.replace('\'', "\\'");
    source.insert_str(
        source.find(anchor).expect("verified ARIA anchor"),
        &fields[1..fields.len() - 1],
    );
    // The Rust binding omits Patchright's isolatedContext parameter. Make the
    // driver's frame-dispatch default explicit; retain trusted Store WebUI access.
    let before = "world: params2.isolatedContext ? \"utility\" : \"main\"";
    if source.matches(before).count() != 2 {
        return Err(Fault("INCOMPATIBLE_DRIVER"));
    }
    source = source.replace(
        before,
        "world: require('./identity.cjs').world(this._frame.url(), params2.isolatedContext)",
    );
    assert!(!source.contains(before));
    atomic_file(&core, source.as_bytes())?;
    let helper = driver.join("package/lib/identity.cjs");
    if helper.try_exists()? {
        return Err(Fault("INCOMPATIBLE_DRIVER"));
    }
    fs::write(helper, include_bytes!("driver/identity.cjs"))?;
    let input = driver.join("package/lib/careful.cjs");
    if input.try_exists()? {
        return Err(Fault("INCOMPATIBLE_DRIVER"));
    }
    fs::write(input, include_bytes!("driver/careful.cjs"))?;
    Ok(())
}

pub fn payload(native: &Value) -> Result<Value> {
    let fault = Fault("IDENTITY_INVALID");
    let agent = native["userAgent"].as_str().ok_or(fault)?;
    let platform = native["platform"].as_str().ok_or(fault)?;
    let hints = native["clientHints"].as_object().ok_or(fault)?;
    if agent.len() > 1024 || platform.len() > 128 || agent.matches("HeadlessChrome/").count() != 1 {
        return Err(fault);
    }
    let mut metadata = serde_json::Map::with_capacity(11);
    for key in [
        "brands",
        "fullVersionList",
        "platform",
        "platformVersion",
        "architecture",
        "bitness",
        "model",
        "mobile",
        "wow64",
        "formFactors",
    ] {
        let value = hints.get(key).ok_or(fault)?;
        match key {
            "brands" | "fullVersionList" => {
                let brands = value.as_array().ok_or(fault)?;
                if !(1..=8).contains(&brands.len())
                    || !brands.iter().any(|v| v["brand"] == "Google Chrome")
                {
                    return Err(fault);
                }
                for brand in brands {
                    if !["brand", "version"].iter().all(|key| {
                        brand[*key]
                            .as_str()
                            .is_some_and(|v| !v.is_empty() && v.len() <= 128)
                    }) {
                        return Err(fault);
                    }
                }
            }
            "mobile" | "wow64" if !value.is_boolean() => return Err(fault),
            "formFactors" => {
                if !value.as_array().is_some_and(|list| {
                    !list.is_empty()
                        && list.len() <= 8
                        && list
                            .iter()
                            .all(|v| v.as_str().is_some_and(|s| s.len() <= 64))
                }) {
                    return Err(fault);
                }
            }
            "mobile" | "wow64" => (),
            _ if !value.as_str().is_some_and(|v| {
                v.len() <= 128 && (matches!(key, "model" | "platformVersion") || !v.is_empty())
            }) =>
            {
                return Err(fault);
            }
            _ => (),
        }
        metadata.insert(key.into(), value.clone());
    }
    let full = hints
        .get("uaFullVersion")
        .and_then(Value::as_str)
        .ok_or(fault)?;
    if full != CHROME_VERSION
        || !hints["fullVersionList"]
            .as_array()
            .expect("validated list")
            .iter()
            .any(|v| v["brand"] == "Google Chrome" && v["version"] == full)
    {
        return Err(fault);
    }
    metadata.insert("fullVersion".into(), Value::from(full));
    let corrected = agent.replace("HeadlessChrome/", "Chrome/");
    assert!(!corrected.contains("HeadlessChrome/"));
    assert_eq!(metadata.len(), 11);
    Ok(json!({"userAgent":corrected,"platform":platform,"userAgentMetadata":metadata}))
}
