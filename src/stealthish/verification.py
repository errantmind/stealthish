"""Page classification and bounded passive verification. No navigation retries."""
import asyncio
from collections import deque
from dataclasses import dataclass
import re
from urllib.parse import urlsplit

from .errors import StealthishError

WAIT_SECONDS = 10.0
POLL_SECONDS = 0.25
SAFE_ROUTES = {"/", "/search", "/turnstile", "/signin", "/login", "/sorry", "/captcha"}

# Runs in the driver's existing isolated world. Return classifications, not text.
INSPECT = r"""() => {
    const visible=e => !!e && e.checkVisibility({checkOpacity:true,checkVisibilityCSS:true}) &&
        [...e.getClientRects()].some(r => r.width>1 && r.height>1);
    const has=s => [...document.querySelectorAll(s)].some(visible);
    const main=document.querySelector('main,#search-results') || document.body;
    const text=main ? main.innerText.slice(0,100000).toLowerCase() : '';
    const ready=!!document.body && ['interactive','complete'].includes(document.readyState);
    const signal=(code,rule,automatic=false)=>({code,rule,automatic});
    const fields="input[type='password'], input[autocomplete='username'], input[type='email']";
    const authForm=root => [...root.querySelectorAll('form')].some(form =>
        visible(form) && [...form.querySelectorAll(fields)].some(visible));
    const authTitle=e => visible(e) && /^(?:sign[ -]?in|log[ -]?in|authentication required)(?:\s+(?:to|with)\s+[^\n]{1,100})?[.!:]?$/i.test(e.innerText.trim());
    const formPresent=has("form input[type='password']") || authForm(document);
    // A form in a sidebar/header, or a prompt to sign in to comment, is optional.
    // Require an explicit sign-in heading in the primary content or a modal.
    const primary=document.querySelector('main,[role="main"]') || document.body;
    const primaryHeading=primary && [...primary.querySelectorAll('h1')].find(e =>
        visible(e) && !e.closest('header,nav,aside,footer,[role="banner"],[role="navigation"],[role="complementary"]'));
    const primaryForms=primary && [...primary.querySelectorAll('form')].filter(form =>
        !form.closest('header,nav,aside,footer,[role="banner"],[role="navigation"],[role="complementary"]'));
    const signInPage=authTitle(primaryHeading) && primaryForms.some(form =>
        visible(form) && [...form.querySelectorAll(fields)].some(visible));
    const modal=[...document.querySelectorAll('dialog:modal,[role="dialog"][aria-modal="true"]')]
        .find(e => visible(e) && authForm(e) && [...e.querySelectorAll('h1,h2,h3,[role="heading"]')].some(authTitle));
    const authRule=modal ? 'blocking-sign-in-dialog' : signInPage ? 'primary-sign-in-form' : null;
    const authentication=authRule ? {state:'required',required:true,scope:'document',rule:authRule} :
        formPresent ? {state:'form-present',required:false} : null;
    let found=null;
    if (/^\s*(?:you['’]ve been blocked by network security|sorry, you have been blocked)[.!]?\s*$/m.test(text))
        found=signal('ACCESS_DENIED','network-denied');
    else if (has('iframe[src*="recaptcha"][title*="challenge" i], iframe[src*="hcaptcha"][title*="challenge" i]'))
        found=signal('CHALLENGE_REQUIRED','image-verification');
    else if (has('iframe[src*="challenges.cloudflare.com"], #challenge-running, #challenge-stage, #cf-challenge-running'))
        found=signal('CHALLENGE_REQUIRED','cloudflare-verification',true);
    else if (has('#captcha-form, #challenge-form, .g-recaptcha, .h-captcha, .anomaly-modal'))
        found=signal('CHALLENGE_REQUIRED','challenge-form',true);
    else if (/^\s*our systems have detected unusual traffic[^\n]*$/m.test(text))
        found=signal('CHALLENGE_REQUIRED','unusual-traffic');
    else if (/^\s*(?:please )?verify you are human to continue[.!]?\s*$/m.test(text))
        found=signal('CHALLENGE_REQUIRED','human-verification-text');
    else if (has("form[action*='consent']"))
        found=signal('CONSENT_REQUIRED','consent-form');
    else if (authRule)
        found=signal('AUTH_REQUIRED',authRule);
    return {signal:found,authentication,ready,documentState:document.readyState};
}"""


def location(url):
    """Keep known route names only. Drop queries, fragments, and variable paths."""
    value = urlsplit(url)
    path = value.path.rstrip("/") or "/"
    if path.startswith("/cdn-cgi/challenge-platform/"):
        path = "/cdn-cgi/challenge-platform/[redacted]"
    elif path not in SAFE_ROUTES:
        path = "/[redacted]"
    return {"host": value.hostname, "route": path}


@dataclass(frozen=True)
class Signal:
    code: str
    rule: str
    automatic: bool = False


AWS_WAF_CHALLENGE = Signal("CHALLENGE_REQUIRED", "aws-waf-challenge-header", True)


async def _inspect_page(page):
    url = page.url
    parsed = urlsplit(url)
    host, route = parsed.hostname or "", parsed.path.rstrip("/")
    route_signal = None
    if host in {"kagi.com", "www.kagi.com"}:
        if route == "/turnstile":
            route_signal = Signal("CHALLENGE_REQUIRED", "kagi-turnstile-route", True)
    if host.startswith("consent."):
        route_signal = Signal("CONSENT_REQUIRED", "consent-route")
    elif parsed.path.startswith(("/sorry/", "/captcha")):
        route_signal = Signal("CHALLENGE_REQUIRED", "challenge-route")
    try:
        state = await page.evaluate(INSPECT)
    except Exception as error:
        # An automatic redirect can replace the document while it is observed.
        # This is an incomplete observation, not clearance or another navigation.
        if "Execution context was destroyed" not in str(error) and \
                "Cannot find context" not in str(error):
            raise
        return {"signal": route_signal, "ready": False, "documentState": "transition", "url": url}
    signal = Signal(**state["signal"]) if state["signal"] else None
    # The known sign-in route must also contain a visible credential form.
    if host in {"kagi.com", "www.kagi.com"} and route in {"/signin", "/login"} and state.get("authentication"):
        route_signal = Signal("AUTH_REQUIRED", "kagi-sign-in-form")
        state["authentication"] = {"state": "required", "required": True,
                                   "scope": "document", "rule": route_signal.rule}
    if route_signal is not None:
        # A visible check takes priority over the login page underneath it.
        if signal is None or signal.code in {"AUTH_REQUIRED", "CONSENT_REQUIRED"} or \
                (route_signal.automatic and signal.automatic):
            signal = route_signal
    if page.url != url:
        state.update(ready=False, documentState="transition")
    state.update(signal=signal, url=url)
    return state


class Verification:
    def __init__(self):
        self.navigation = {}
        # Response events precede the main-frame commit. A response for the next
        # document must not clear a check on the still-displayed document.
        self._pending_documents = {}
        self._waf_documents = {}
        self.attempts = {}
        self.authentication = {}
        self.deadline = 0.0
        self.wait_deadline = None

    def begin(self, deadline):
        self.deadline = deadline
        self.wait_deadline = None
        self.navigation.clear()
        self.attempts.clear()
        self.authentication.clear()

    def forget(self, tab):
        self.navigation.pop(tab, None)
        self._pending_documents.pop(tab, None)
        self._waf_documents.pop(tab, None)
        self.attempts.pop(tab, None)
        self.authentication.pop(tab, None)

    def response(self, tab, page, response):
        """Read existing main-document events; never request headers or bodies."""
        try:
            request = response.request
            if not request.is_navigation_request() or request.frame != page.main_frame:
                return
            item = {**location(response.url), "httpStatus": response.status}
            headers = response.headers  # The driver normalizes header names to lowercase.
            if headers.get("x-amzn-waf-action", "").strip().lower() == "challenge":
                item["wafAction"] = "challenge"
            if not (300 <= response.status < 400 or response.status in {204, 205}):
                # Use the full URL only in memory to match the frame commit.
                # Diagnostics contain the redacted route, not the query string.
                status = response.status if item.get("wafAction") else None
                self._pending_documents[tab] = (response.url.partition("#")[0], status)
            ids = {name: headers[name] for name in ("cf-ray", "x-request-id")
                   if name in headers and re.fullmatch(r"[A-Za-z0-9_.:-]{1,128}", headers[name])}
            if ids:
                item["requestIds"] = ids
            self.navigation.setdefault(tab, deque(maxlen=12)).append(item)
        except Exception:
            # Some responses (for example, a detached frame) cannot be observed.
            return

    def committed(self, tab, url):
        url = url.partition("#")[0]
        pending = self._pending_documents.pop(tab, None)
        if pending and pending[0] == url:
            if pending[1] is not None:
                self._waf_documents[tab] = pending
                return
            # A new document can have the same URL as the challenge.
            self._waf_documents.pop(tab, None)
        elif tab in self._waf_documents and self._waf_documents[tab][0] != url:
            self._waf_documents.pop(tab)

    async def inspect(self, tab, page):
        state = await _inspect_page(page)
        document = self._waf_documents.get(tab)
        if document and document[0] == state["url"].partition("#")[0]:
            signal = state["signal"]
            if signal is None or signal.code in {"AUTH_REQUIRED", "CONSENT_REQUIRED"}:
                state["signal"] = AWS_WAF_CHALLENGE
            state["httpStatus"] = document[1]
        return state

    def record(self, tab, page, signal, state=None):
        now = asyncio.get_running_loop().time()
        if tab not in self.attempts:
            self.attempts[tab] = {
                "started": now, "rule": signal.rule, "initialRule": signal.rule,
                "code": signal.code, "automatic": signal.automatic, "outcome": "waiting",
            }
        record = self.attempts[tab]
        current = state["signal"] if state is not None else signal
        record.update(final=location(state["url"] if state else page.url),
                      finalRule=current.rule if current else None,
                      code=current.code if current else None,
                      elapsedMs=round((now - record["started"]) * 1000),
                      navigation=list(self.navigation.get(tab, ())))
        if state is not None:
            record.update(documentReady=state["ready"], documentState=state["documentState"])
            if "httpStatus" in state:
                record["httpStatus"] = state["httpStatus"]
            else:
                record.pop("httpStatus", None)
        return record

    def details(self, tab):
        record = self.attempts.get(tab)
        return {key: value for key, value in record.items() if key != "started"} if record else None

    def error(self, tab, page, signal, outcome, state=None):
        record = self.record(tab, page, signal, state)
        code = signal.code if signal else "TIMEOUT"
        record.update(outcome=outcome, code=code)
        site = "Kagi" if (urlsplit(page.url).hostname or "").removeprefix("www.") == "kagi.com" else "The site"
        message = None
        if code == "TIMEOUT":
            message = "The returned document did not finish loading. No active verification was observed."
        elif code == "AUTH_REQUIRED":
            message = ("A sign-in dialog blocks this page." if signal.rule == "blocking-sign-in-dialog"
                       else "This document is a sign-in page.")
            message += " Credentials require user input. Other public pages on this site remain available."
        elif code == "CHALLENGE_REQUIRED":
            if outcome == "human-required":
                message = f"{site} presents a verification check. Normal browsing is suspended. No retry was made."
            elif outcome == "interrupted":
                message = f"{site} verification was interrupted. The site remains paused. No retry was made."
            elif outcome == "still-present":
                message = f"{site} verification is still present. The site remains paused. No retry was made."
            else:
                duration = round(record["elapsedMs"] / 1000, 1)
                cause = f" (AWS WAF, HTTP {state['httpStatus']})" if signal == AWS_WAF_CHALLENGE else ""
                message = f"{site} verification did not complete within {duration:g} seconds{cause}. The site is paused. No retry was made."
        data = {"verification": self.details(tab)}
        if code == "AUTH_REQUIRED":
            data.update(pauseScope="document", authentication=state.get("authentication") if state else None)
        return StealthishError(code, message=message, data=data)

    @staticmethod
    def ready(state):
        # Search layout is not evidence of a challenge. Parsing happens later.
        return state["ready"] and state["signal"] is None and \
            urlsplit(state["url"]).scheme in {"http", "https"}

    async def check(self, tab, page, *, state=None):
        state = await self.inspect(tab, page) if state is None else state
        self.authentication[tab] = state.get("authentication")
        signal = state["signal"]
        if signal is None:
            return False
        if not signal.automatic:
            raise self.error(tab, page, signal, "human-required", state)
        loop = asyncio.get_running_loop()
        if self.wait_deadline is None:
            # Leave a small margin for returning the pause before the action timer.
            self.wait_deadline = min(loop.time() + WAIT_SECONDS, self.deadline - 0.1)
        self.record(tab, page, signal, state)
        try:
            async with asyncio.timeout_at(self.wait_deadline):
                while True:
                    await asyncio.sleep(POLL_SECONDS)
                    state = await self.inspect(tab, page)
                    self.authentication[tab] = state.get("authentication")
                    current = state["signal"]
                    if current is not None and not current.automatic:
                        raise self.error(tab, page, current, "human-required", state)
                    self.record(tab, page, signal, state)
                    if self.ready(state):
                        self.attempts[tab]["outcome"] = "cleared"
                        return True
        except TimeoutError:
            current = state["signal"]
            raise self.error(tab, page, current, "deadline" if current else "document-timeout", state) from None
        except asyncio.CancelledError:
            self.error(tab, page, state["signal"], "interrupted", state)
            raise

    def interrupted(self, tab):
        record = self.attempts.get(tab)
        if record and record.get("finalRule") and record["outcome"] in {"waiting", "interrupted"}:
            return StealthishError(record["code"],
                                  message="Verification was interrupted. The site remains paused. No retry was made.",
                                  data={"verification": self.details(tab)})
        return None
