"""One foreground owner and one active request. No service or queue."""
import asyncio
import contextlib
import secrets
import tempfile
from urllib.parse import urlsplit

from .blocker import start_blocker
from .blocker_policy import blocker_policy, enable_initial_store, store_registration
from .host import WINDOWS
from .compatibility import identity_payload, launch_options, select_driver
from .config import SessionConfig
from .errors import StartupError, StealthishError
from .input import Input
from .localcheck import NATIVE, check_filtering, local_check_server
from .operations import execute
from .ownership import ProfileLock, private_directory
from .protocol import Request, Result
from .references import References
from .release import load_release
from .verification import Verification
from .visual import Observations
from .challenges import Challenges, PAUSE_CODES


class BrowserSession:
    def __init__(self, config: SessionConfig):
        self.config = config
        self._lock = ProfileLock(config.data_dir)
        self._maintenance = False
        self._initialize = False
        self._driver_selection = None
        self._runtime = None
        self._context = None
        self._busy = None
        self._ready = False
        self._closing = False
        self.pages = {}
        self.access, self.clock = {}, 0
        self.closed_tabs = []
        self.selected = None
        self.paused, self.pause_origins = {}, {}
        self.pause_errors = {}
        self.paused_sites = set()
        self.verification = Verification()
        self.refs = References()
        self.images = Observations()
        self.challenges = Challenges(config)
        self.pending_search = {}
        self.input = Input()
        self.effect = "none"
        self._popup_tasks = set()

    async def _maintenance_open(self, lock, *, initialize=False):
        if lock.root != self.config.data_dir or lock.fd is None:
            raise StartupError("PROFILE_BUSY")
        self._lock = lock
        self._maintenance = True
        self._initialize = initialize
        return await self.__aenter__()

    async def __aenter__(self):
        if self._ready or self._runtime is not None:
            raise StartupError("SESSION_BUSY")
        if not self._maintenance:
            self._lock.acquire()
        try:
            self.release = load_release(self.config, _maintenance=self._maintenance)
            if not self._initialize and not (self.config.data_dir / "state/blocker.json").is_file():
                raise StartupError("BLOCKER_SETUP_REQUIRED")
            for name in ("profile", "artifacts"):
                private_directory(self.config.data_dir / name)
            self._driver_selection = select_driver(self.release)
            self._driver_selection.__enter__()
            from patchright.async_api import async_playwright
            self._runtime = await async_playwright().start()
            async with asyncio.timeout(120):
                await self._start_browser()
            self._ready = True
            return self
        except BaseException as error:
            await self.close()
            if isinstance(error, (StartupError, asyncio.CancelledError, KeyboardInterrupt)):
                raise
            raise StartupError("BROWSER_ERROR") from None

    async def _start_browser(self):
        # The native calibration profile contains synthetic local data only.
        with tempfile.TemporaryDirectory(prefix="calibrate-", dir=self.config.data_dir / "state") as path:
            with local_check_server() as (origin, token, receipts):
                calibration = await self._runtime.chromium.launch_persistent_context(
                    path, **launch_options(self.release))
                try:
                    if calibration.browser.version != self.release.metadata["browserVersion"]:
                        raise StartupError("RELEASE_INVALID")
                    page = calibration.pages[0]
                    await page.goto(f"{origin}/{token}", wait_until="domcontentloaded")
                    payload = identity_payload(await page.evaluate(NATIVE))
                finally:
                    await calibration.close()
                options = launch_options(self.release, payload, headless=self.config.headless)
                options['ignore_default_args'] += ['--disable-background-networking', '--disable-default-apps', '--disable-extensions']
                launch = self._runtime.chromium.launch_persistent_context
                profile = self.config.data_dir / 'profile'
                # First-run processing can replace Default/Preferences. Check emptiness under
                # the profile lock before the probe launch creates any Chrome files.
                fresh_windows_install = WINDOWS and self._maintenance and self._initialize and not any(profile.iterdir())
                self._context = await launch(str(profile), **options)
                policy = await blocker_policy(self._context)
                if WINDOWS and self._maintenance and policy in {'allowlisted', 'unmanaged'}:
                    present = await store_registration(self._context, wait=False, missing_ok=fresh_windows_install)
                    if fresh_windows_install and present is None:
                        await self._context.close()
                        self._context = None
                        # Headless Chrome still adds --no-first-run. Override it for this launch only.
                        first_options = {**options, 'args': [*options['args'], '--force-first-run']}
                        self._context = await launch(str(profile), **first_options)
                        if await blocker_policy(self._context) in {'allowlisted', 'unmanaged'}:
                            await enable_initial_store(self._context)
                self._context.set_default_timeout(self.config.action_timeout * 1000)
                cdp = await self._context.browser.new_browser_cdp_session()
                try:
                    await cdp.send('Stealthish.setIdentity', payload)
                    await start_blocker(self._context, self.config, maintenance=self._maintenance,
                                        initialize=self._initialize)
                    self._initialize = False
                    await check_filtering(self._context, origin, token, receipts)
                    if (await cdp.send('Stealthish.identityStatus'))['errors']:
                        raise StartupError('INCOMPATIBLE_DRIVER')
                finally:
                    await cdp.detach()
        # Do not expose extension setup or local startup pages to callers.
        for page in list(self._context.pages):
            await page.close()
        self._context.on("page", self._page_added)
        await self.new_page()

    async def restart(self):
        # Ownership and the selected driver remain held throughout this transition.
        release = load_release(self.config)
        if release.metadata != self.release.metadata:
            raise StealthishError("RELEASE_INVALID")
        self.effect = "unknown"
        try:
            await self._context.close()
            self._context = None
            self.pages.clear()
            self.access.clear()
            self.closed_tabs.clear()
            self.selected = None
            self.refs = References()
            self.images = Observations()
            self.challenges = Challenges(self.config)
            self.pending_search.clear()
            self.input = Input()
            self.paused.clear()
            self.pause_origins.clear()
            self.paused_sites.clear()
            self.pause_errors.clear()
            self.verification = Verification()
            await self._start_browser()
        except BaseException:
            # No partial session is offered after failed or cancelled restart.
            await self.close()
            raise

    def _page_added(self, page):
        if page in self.pages.values():
            return
        if len(self.pages) >= self.config.tab_limit and self.config.headless:
            if self.config.tab_policy == "strict":
                task = asyncio.create_task(page.close())
                self._popup_tasks.add(task)
                task.add_done_callback(self._popup_tasks.discard)
                return
            victim = self._victim()
            if victim:
                task = asyncio.create_task(self._evict(victim))
                self._popup_tasks.add(task)
                task.add_done_callback(self._popup_tasks.discard)
        tab = secrets.token_hex(12)
        self.pages[tab] = page
        self.touch(tab)
        if self.config.headless:
            self.input.attach(page)
            page.on("response", lambda response: self.verification.response(tab, page, response))
        page.on("framenavigated", lambda frame: self._frame_navigated(tab, page, frame))
        page.on("close", lambda: self._page_closed(tab))
        if self.selected is None:
            self.selected = tab

    def _frame_navigated(self, tab, page, frame):
        self.invalidate(tab)
        # Authentication applies to one document. Check the next document afresh.
        if frame == page.main_frame:
            self.verification.committed(tab, frame.url)
            if self.paused.get(tab) == "AUTH_REQUIRED":
                self.clear_pause(tab)

    def _refresh_paused_sites(self):
        self.paused_sites = {site for tab, site in self.pause_origins.items()
                             if site and self.paused.get(tab) not in {None, "AUTH_REQUIRED"}}

    def _page_closed(self, tab):
        self.pages.pop(tab, None)
        self.access.pop(tab, None)
        self.refs.invalidate(tab)
        self.images.forget(tab)
        self.challenges.forget(tab)
        self.pending_search.pop(tab, None)
        self.paused.pop(tab, None)
        self.pause_errors.pop(tab, None)
        self.verification.forget(tab)
        self.pause_origins.pop(tab, None)
        self._refresh_paused_sites()
        if self.selected == tab:
            self.selected = max(self.pages, key=lambda key: self.access.get(key, 0), default=None)

    def touch(self, tab):
        self.clock += 1
        self.access[tab] = self.clock

    def _victim(self):
        candidates = [key for key in self.pages if key != self.selected]
        return min(candidates, key=lambda key: self.access.get(key, 0), default=None)

    async def _evict(self, tab):
        page = self.pages.get(tab)
        if page is not None:
            await page.close()
            self.closed_tabs.append(tab)
            self.closed_tabs = self.closed_tabs[-20:]

    async def new_page(self):
        if len(self.pages) >= self.config.tab_limit:
            victim = self._victim()
            if self.config.tab_policy != "lru" or victim is None:
                raise StealthishError("TAB_LIMIT")
            await self._evict(victim)
        page = await self._context.new_page()
        self._page_added(page)
        tab = next(key for key, value in self.pages.items() if value is page)
        self.selected = tab
        return tab, page

    def page(self, params):
        tab = params.get("tabId", self.selected)
        if not isinstance(tab, str) or tab not in self.pages or self.pages[tab].is_closed():
            raise StealthishError("TAB_NOT_FOUND")
        self.selected = tab
        self.touch(tab)
        return tab, self.pages[tab]

    def invalidate(self, tab):
        self.refs.invalidate(tab)
        self.images.invalidate(tab)

    def clear_pause(self, tab):
        self.paused.pop(tab, None)
        self.pause_errors.pop(tab, None)
        self.challenges.forget(tab)
        self.pause_origins.pop(tab, None)
        self._refresh_paused_sites()

    def pause(self, tab, code, url, error=None):
        changed = self.paused.get(tab) != code
        self.paused[tab] = code
        self.pause_errors[tab] = error or StealthishError(code)
        self.pause_errors[tab].data.update(tabId=tab, pauseScope="document" if code == "AUTH_REQUIRED" else "site")
        site = self.pause_origins.get(tab) or urlsplit(url).hostname
        self.pause_origins[tab] = site
        self._refresh_paused_sites()
        if code == "CHALLENGE_REQUIRED":
            self.challenges.start(tab, url, self.pages[tab].url)
        else:
            self.challenges.forget(tab)
        if changed:
            self.invalidate(tab)

    def check_site_pause(self, url):
        site = urlsplit(url).hostname
        if site in self.paused_sites:
            tab = next(key for key, value in self.pause_origins.items()
                       if value == site and self.paused.get(key) != "AUTH_REQUIRED")
            raise self.pause_errors[tab]

    async def check_pause(self, tab, page, initiating_url=None, *, allow_auth_navigation=False):
        previous = self.paused.get(tab)
        if previous and previous != "AUTH_REQUIRED":
            raise self.pause_errors[tab]
        self.check_site_pause(page.url)
        state = None
        if previous == "AUTH_REQUIRED":
            state = await self.verification.inspect(tab, page)
            self.verification.authentication[tab] = state.get("authentication")
            if state["signal"] is None and not state["ready"]:
                if allow_auth_navigation:
                    return False
                raise self.pause_errors[tab]
        try:
            cleared = await self.verification.check(tab, page, state=state)
            if previous == "AUTH_REQUIRED":
                self.clear_pause(tab)
            return cleared
        except StealthishError as error:
            if error.code in PAUSE_CODES:
                self.pause(tab, error.code, initiating_url or page.url, error)
            if error.code == "AUTH_REQUIRED" and allow_auth_navigation:
                return False
            raise
        except BaseException:
            error = self.verification.interrupted(tab)
            if error:
                self.pause(tab, error.code, initiating_url or page.url, error)
            raise

    async def execute(self, request: Request | dict) -> Result:
        if not isinstance(request, Request):
            request = Request.parse(request)
        if not self._ready:
            return Result(request.id, status="error", code="SESSION_CLOSED")
        if self._busy is not None:
            return Result(request.id, status="error", code="SESSION_BUSY")
        self._busy = asyncio.current_task()
        self.effect = "none"
        result = None
        try:
            timeout = self.config.action_timeout
            if request.operation in {"navigate", "tabs", "search"} and "timeoutMs" in request.params:
                value = request.params["timeoutMs"]
                if type(value) not in {int, float} or not 1 <= value <= 600000:
                    raise StealthishError("INVALID_REQUEST")
                timeout = max(timeout, value / 1000 + 20)
            self.verification.begin(asyncio.get_running_loop().time() + timeout)
            async with asyncio.timeout(timeout):
                result = await execute(self, request)
            if self.closed_tabs:
                result.data["closedTabs"] = self.closed_tabs.copy()
                result.warnings.append("Inactive tabs were closed to retain the tab limit.")
                self.closed_tabs.clear()
        except asyncio.CancelledError:
            # Keep Python task cancellation. Never replay a partially sent action.
            raise
        except StealthishError as error:
            paused = error.code in PAUSE_CODES | {"MANUAL_ACCESS"}
            result = Result(request.id, status="paused" if paused else "error", code=error.code,
                            effect=self.effect, data={"message": str(error), **error.data})
            tab = error.data.get("tabId")
            if paused and self.config.headless and tab in self.pages:
                try:
                    async with asyncio.timeout(15):
                        observed = await self.challenges.result(self, tab, self.pages[tab], request.id)
                    # Keep the navigation record, but show the current page state.
                    observed.data = {**error.data, **observed.data}
                    result = observed
                except asyncio.CancelledError:
                    raise
                except Exception:
                    result.data["challenge"] = self.challenges.info(tab)
                    result.warnings.append("The page image was not captured. Request a screenshot before input.")
        except TimeoutError:
            result = Result(request.id, status="error", code="TIMEOUT", effect=self.effect)
        except Exception as error:
            from patchright.async_api import TimeoutError as DriverTimeout
            code = "TIMEOUT" if isinstance(error, DriverTimeout) else "BROWSER_ERROR"
            result = Result(request.id, status="error", code=code, effect=self.effect)
        finally:
            self._busy = None
        observations = [self.verification.details(tab) for tab in self.verification.attempts]
        if observations and "verification" not in result.data:
            result.data["verification"] = observations[-1]
        tab = result.data.get("tabId")
        if tab in self.verification.authentication:
            authentication = self.verification.authentication[tab]
            if authentication is None:
                result.data.pop("authentication", None)
            else:
                result.data["authentication"] = authentication
        if result.status != "paused":
            result.data.pop("pauseScope", None)
        if request.operation == "close":
            await self.close()
        return result

    async def close(self):
        if self._closing:
            return
        self._closing = True
        self._ready = False
        try:
            if self._busy and self._busy is not asyncio.current_task():
                self._busy.cancel()
                with contextlib.suppress(asyncio.CancelledError, Exception):
                    await self._busy
            for task in list(self._popup_tasks):
                task.cancel()
            if self._context:
                with contextlib.suppress(Exception):
                    async with asyncio.timeout(15):
                        await self._context.close()
            if self._runtime:
                with contextlib.suppress(Exception):
                    async with asyncio.timeout(15):
                        await self._runtime.stop()
        finally:
            self._context = self._runtime = None
            if self._driver_selection is not None:
                self._driver_selection.__exit__(None, None, None)
                self._driver_selection = None
            self.pages.clear()
            self.access.clear()
            self.closed_tabs.clear()
            self.selected = None
            self.paused.clear()
            self.pause_origins.clear()
            self.paused_sites.clear()
            self.pause_errors.clear()
            self.verification = Verification()
            self.refs = References()
            self.images = Observations()
            self.challenges = Challenges(self.config)
            self.pending_search.clear()
            self._lock.close()
            self._closing = False

    async def __aexit__(self, *_):
        await self.close()
