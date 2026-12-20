//! One owned context and one operation in flight. Keep browser handles inside
//! the runtime; do not expose evaluation, CDP, or access to internal pages.
use crate::{
    browser::Browser,
    config::Config,
    data::*,
    downloads::Downloads,
    observe::{self, Observations, flag, number, string},
    verification::{PendingSearch, Verification, is_pause},
};
use arrayvec::{ArrayString, ArrayVec};
use playwright_rs::{GotoOptions, Page, WaitUntil, server::channel_owner::ChannelOwner};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fmt::Write,
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Request {
    pub schema_version: u8,
    pub id: String,
    pub operation: String,
    pub params: Value,
}
impl Request {
    pub const COLLECTION_MS: u64 = 30_000;
    pub fn is_navigation(&self) -> bool {
        matches!(
            self.operation.as_str(),
            "navigate" | "search" | "manual_open"
        ) || (self.operation == "tabs"
            && self.params["action"] == "new"
            && self.params.get("url").is_some())
    }
    pub fn validate(&self) -> Result<()> {
        if self.schema_version != 1 || self.id.is_empty() || self.id.len() > 128 {
            return Err(Fault("INVALID_REQUEST"));
        }
        let keys: &[&str] = match self.operation.as_str() {
            "navigate" => &[
                "action",
                "url",
                "tabId",
                "tabPolicy",
                "waitUntil",
                "timeoutMs",
            ],
            "snapshot" => &[
                "tabId",
                "maxChars",
                "saveArtifact",
                "saveOnTruncation",
                "boxes",
            ],
            "search" => &[
                "query",
                "engine",
                "tabId",
                "tabPolicy",
                "maxChars",
                "timeoutMs",
                "saveOnTruncation",
            ],
            "extract" => &[
                "tabId",
                "maxChars",
                "saveArtifact",
                "saveOnTruncation",
                "includeHtml",
            ],
            "screenshot" => &["tabId", "clip", "fullPage", "waitAfterMs"],
            "interact" => &[
                "action",
                "tabId",
                "ref",
                "selector",
                "text",
                "key",
                "x",
                "y",
                "waitAfterMs",
                "imageId",
                "verificationId",
                "signIn",
            ],
            "tabs" => &["tabId", "action", "url", "waitUntil", "timeoutMs"],
            "restart" => &["acknowledgeStateLoss"],
            "resume" => &["tabId", "confirmed"],
            "manual_open" => &["url"],
            "session_status" | "close" => &[],
            _ => return Err(Fault("INVALID_REQUEST")),
        };
        if !self
            .params
            .as_object()
            .is_some_and(|p| p.keys().all(|k| keys.contains(&k.as_str())))
        {
            return Err(Fault("INVALID_REQUEST"));
        }
        if let Some(sign_in) = self.params.get("signIn") {
            // The caller must know the account before the first input. Never probe the
            // site to discover whether an address is registered. No credential is stored.
            if !matches!(
                sign_in["accountEvidence"].as_str(),
                Some("user-confirmed" | "prior-sign-in")
            ) {
                return Err(Fault("ACCOUNT_UNKNOWN"));
            }
            let action = self.params["action"].as_str();
            if !sign_in.as_object().is_some_and(|fields| fields.len() == 2)
                || string(sign_in, "origin", 320)?.is_empty()
                || string(&self.params, "tabId", 64)?.is_empty()
                || string(&self.params, "ref", 96)?.is_empty()
                || !matches!(action, Some("fill" | "type" | "press" | "click"))
                || (action == Some("press")
                    && !matches!(self.params["key"].as_str(), Some("Enter" | "Tab")))
                || ["selector", "imageId", "verificationId", "x", "y"]
                    .iter()
                    .any(|key| self.params.get(key).is_some())
            {
                return Err(Fault("INVALID_REQUEST"));
            }
        }
        Ok(())
    }
}
pub fn reply(id: &str) -> Value {
    json!({"schemaVersion":1,"id":id,"status":"ok","code":"OK","effect":"none","data":{},"truncation":{"truncated":false},"warnings":[]})
}
pub fn failed(id: &str, fault: Fault, effect: &str) -> Value {
    let mut r = reply(id);
    let pause = is_pause(fault) || fault.0 == "MANUAL_ACCESS";
    r["status"] = json!(if pause {
        "paused"
    } else if fault.0 == "CANCELLED" {
        "cancelled"
    } else {
        "error"
    });
    r["code"] = json!(fault.0);
    r["effect"] = json!(effect);
    r["data"] = json!({"message":fault.message()});
    if pause && fault.0 != "MANUAL_ACCESS" {
        r["data"]["pauseScope"] =
            json!(if matches!(fault.0, "AUTH_REQUIRED" | "CONSENT_REQUIRED") {
                "document"
            } else {
                "site"
            });
    }
    r
}

struct Tab {
    id: ArrayString<24>,
    page: Option<Page>,
    seen: u64,
    observations: Observations,
    login_form: bool,
    optional_sign_in: bool,
    document_pause: Option<Fault>,
    verification: Option<Verification>,
    pending_search: Option<PendingSearch>,
    observed_rule: ArrayString<96>,
    document_ready: ArrayString<16>,
    document_stamp: Option<([u8; 32], u64)>,
    // No raw headers or full URL: keep only the response facts needed to scope a pause.
    network: Arc<Mutex<(u32, DocumentResponse, ArrayVec<DocumentResponse, 12>)>>,
}
impl Default for Tab {
    fn default() -> Self {
        Self {
            id: ArrayString::new(),
            page: None,
            seen: 0,
            observations: Observations::default(),
            login_form: false,
            optional_sign_in: false,
            document_pause: None,
            verification: None,
            pending_search: None,
            observed_rule: ArrayString::new(),
            document_ready: ArrayString::new(),
            document_stamp: None,
            network: Arc::new(Mutex::new((
                0,
                DocumentResponse::default(),
                ArrayVec::new(),
            ))),
        }
    }
}
#[derive(Clone, Copy, Default)]
struct DocumentResponse {
    revision: u64,
    address: [u8; 32],
    request_start: [u8; 32],
    restricted_host: ArrayString<253>,
    status: u16,
    source: &'static str,
    route: ArrayString<256>,
    request_id: ArrayString<128>,
    restriction: Option<Fault>,
    retry_not_before: Option<Duration>,
}

struct Responses {
    pending: Vec<(playwright_rs::protocol::Frame, DocumentResponse)>,
    overflow: bool,
}

struct PopupLimits {
    recency: ArrayVec<(Page, u64), 20>,
    selected: Option<Page>,
    inspected: Option<Page>,
    closing: ArrayVec<Page, 64>,
    failed: bool,
}

struct SitePause {
    tab_id: ArrayString<24>,
    fault: Fault,
    response: DocumentResponse,
}

pub struct Session {
    pub browser: Browser,
    tabs: Vec<Tab>,
    active: usize,
    inspected: Option<usize>,
    tick: u32,
    session_id: ArrayString<32>,
    evicted: ArrayVec<ArrayString<24>, 64>,
    engines: Value,
    config: Config,
    artifacts: Artifacts,
    downloads: Downloads,
    scratch: String,
    paused: ArrayVec<SitePause, 64>,
    failure_response: Option<DocumentResponse>,
    responses: Arc<Mutex<Responses>>,
    popup_limits: Arc<Mutex<PopupLimits>>,
    pub effect: &'static str,
}

fn domain(url: &url::Url) -> &str {
    url.host_str()
        .map(|v| psl::domain_str(v).unwrap_or(v))
        .unwrap_or("")
}
fn download_navigation(error: &playwright_rs::Error) -> bool {
    let (playwright_rs::Error::ProtocolError(message) | playwright_rs::Error::ServerError(message)) =
        error
    else {
        return false;
    };
    // The binding appends a space and stack trace. Do not match text in the URL or stack.
    message.lines().next().is_some_and(|line| {
        let reason = line.split_once(" at ").map_or(line, |(reason, _)| reason);
        reason.trim_end().ends_with("Download is starting")
    })
}
fn document_address(url: &str) -> [u8; 32] {
    // A fragment does not identify a different HTTP resource. Do not store queries or credentials.
    Sha256::digest(
        url.split_once('#')
            .map_or(url, |(address, _)| address)
            .as_bytes(),
    )
    .into()
}
impl Tab {
    fn sign_in_origin(&self) -> Option<url::Url> {
        match self.document_pause {
            Some(Fault("AUTH_REQUIRED"))
                if self.observed_rule.as_str() == "sign-in-document-or-dialog" => {}
            None if self.optional_sign_in => {}
            _ => return None,
        }
        let current = self.page.as_ref()?.url();
        if self.document_stamp?.0 != document_address(&current) {
            return None;
        }
        http_url(&current).ok()
    }
    fn response_for(&self, url: &str) -> DocumentResponse {
        let response = self.network.lock().expect("tab network state").1;
        if response.status != 0 && response.address == document_address(url) {
            response
        } else {
            DocumentResponse::default()
        }
    }
}
impl DocumentResponse {
    fn record(&mut self, mut received: Self) {
        received.revision = self.revision.saturating_add(1);
        *self = received;
    }
    fn received(
        url: &str,
        status: u16,
        headers: impl Iterator<Item = (impl AsRef<str>, impl AsRef<str>)>,
    ) -> Self {
        let mut restriction = match status {
            401 => Some(Fault("AUTH_REQUIRED")),
            403 => Some(Fault("ACCESS_DENIED")),
            429 => Some(Fault("RATE_LIMITED")),
            _ => None,
        };
        let mut retry_not_before = None;
        let mut source = if restriction.is_some() {
            "http-status"
        } else {
            ""
        };
        let mut request_id = ArrayString::new();
        for (name, value) in headers {
            let key = name.as_ref();
            let value = value.as_ref().trim();
            if (key.eq_ignore_ascii_case("cf-ray") || key.eq_ignore_ascii_case("x-request-id"))
                && value.len() <= 128
                && value.bytes().all(|v| v.is_ascii_graphic())
            {
                request_id = ArrayString::from(value).expect("bounded request ID");
            }
            if status == 429 {
                if key.eq_ignore_ascii_case("retry-after")
                    && !value.is_empty()
                    && value.len() <= 128
                {
                    let deadline = if value.bytes().all(|b| b.is_ascii_digit()) {
                        let delay_s = value.parse::<u64>().unwrap_or(u64::MAX);
                        let now = SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .unwrap_or_default();
                        Some(now.saturating_add(Duration::from_secs(delay_s)))
                    } else {
                        chrono::DateTime::parse_from_rfc2822(value)
                            .ok()
                            .map(|date| Duration::from_secs(date.timestamp().max(0) as u64))
                    };
                    retry_not_before = retry_not_before.max(deadline);
                }
            } else if key.eq_ignore_ascii_case("x-amzn-waf-action")
                && value.eq_ignore_ascii_case("captcha")
            {
                restriction = Some(Fault("CHALLENGE_REQUIRED"));
                source = "x-amzn-waf-action:captcha";
            } else if (key.eq_ignore_ascii_case("x-amzn-waf-action")
                || key.eq_ignore_ascii_case("cf-mitigated"))
                && value.eq_ignore_ascii_case("challenge")
                && !restriction.is_some_and(|f| f.0 == "CHALLENGE_REQUIRED")
            {
                restriction = Some(Fault("VERIFICATION_PENDING"));
                source = if key.eq_ignore_ascii_case("cf-mitigated") {
                    "cf-mitigated:challenge"
                } else {
                    "x-amzn-waf-action:challenge"
                };
            }
        }
        let restricted_host = if restriction.is_some() {
            http_url(url)
                .ok()
                .and_then(|address| ArrayString::from(address.host_str()?).ok())
                .unwrap_or_default()
        } else {
            ArrayString::new()
        };
        let mut route = ArrayString::new();
        if let Ok(url) = http_url(url) {
            for ch in url.path().chars() {
                if route.try_push(ch).is_err() {
                    break;
                }
            }
        }
        let address = document_address(url);
        Self {
            revision: 0,
            address,
            request_start: address,
            restricted_host,
            status,
            source,
            route,
            request_id,
            restriction,
            retry_not_before,
        }
    }
    fn retry_after_s(self) -> Option<u64> {
        self.retry_not_before.map(|until| {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default();
            let remaining = until.saturating_sub(now);
            // Round the remaining interval, not both timestamps. A fresh 90 s delay reports 90 s.
            remaining
                .as_secs()
                .saturating_add(u64::from(remaining.subsec_nanos() != 0))
        })
    }
}
impl Session {
    pub async fn restart(&mut self, root: &Path) -> Result<()> {
        self.browser.close().await?;
        *self = Self::open(root, self.config.clone()).await?;
        Ok(())
    }
    pub fn failure_context(&self, result: &mut Value) {
        if !self.config.headless
            || (result["status"] != "paused" && result["code"] != "HTTP_DOCUMENT_REJECTED")
        {
            return;
        }
        if let Some(index) = self.inspected {
            let tab = &self.tabs[index];
            result["data"]["tabId"] = json!(tab.id.as_str());
            if result["code"] == "AUTH_REQUIRED"
                && let Some(url) = tab.sign_in_origin()
            {
                result["data"]["authentication"] = json!({
                    "state":"required", "required":true, "origin":&url[..url::Position::BeforePath],
                    "input":"existing-account"
                });
            }
            if tab.document_pause.is_some() || self.paused.iter().any(|p| p.tab_id == tab.id) {
                result["data"]["manualPauseRecheck"] = json!(true);
            }
            let network = tab.network.lock().expect("network diagnostics");
            let mut events = json!([]);
            for response in &network.2 {
                events.as_array_mut().expect("events").push(json!({"route":response.route.as_str(), "httpStatus":response.status, "requestId":response.request_id.as_str(), "rule":response.source}));
            }
            result["data"]["diagnostics"] = json!({"finalRule":tab.observed_rule.as_str(), "documentReady":tab.document_ready.as_str(), "responses":events});
            if let Some(encounter) = &tab.verification {
                result["data"]["challenge"] = encounter.details(
                    self.config.verification_actions,
                    self.config.verification_timeout,
                );
            }
        }
        if let Some(response) = self.failure_response {
            // A closed or evicted tab no longer has a live slot. Its ID is still the
            // operator's handle for the restriction, including any unexpired Retry-After.
            if self.inspected.is_none()
                && let Some(pause) = self
                    .paused
                    .iter()
                    .find(|p| p.response.restricted_host == response.restricted_host)
            {
                result["data"]["tabId"] = json!(pause.tab_id.as_str());
                result["data"]["tabOpen"] = json!(false);
                result["data"]["manualPauseRecheck"] = json!(true);
            }
            if response.status != 0 {
                result["data"]["httpStatus"] = json!(response.status);
            }
            if let Some(seconds) = response.retry_after_s() {
                result["data"]["retryAfterSeconds"] = json!(seconds);
                if seconds > 0 {
                    let mut message = ArrayString::<192>::new();
                    write!(message, "The site rate-limited this request (HTTP 429). Retry-After: {seconds} seconds remaining. No request was repeated.").expect("bounded rate limit message");
                    result["data"]["message"] = json!(message.as_str());
                }
            }
        }
    }
    pub async fn open(root: &Path, config: Config) -> Result<Self> {
        let receipt = root.join("state/blocker.json");
        if !receipt.is_file() {
            return Err(Fault("BLOCKER_SETUP_REQUIRED"));
        }
        let prior: Value = serde_json::from_slice(&read_small(&receipt, 8192)?)?;
        if prior["provider"] != "store" || prior["id"] != STORE_ID {
            return Err(Fault("BLOCKER_PROVIDER_CHANGED"));
        }
        let browser = Browser::open(root, &config, false, false).await?;
        if prior != browser.blocker {
            atomic_file(&receipt, &serde_json::to_vec(&browser.blocker)?)?;
        }
        let responses = Arc::new(Mutex::new(Responses {
            pending: Vec::with_capacity(128),
            overflow: false,
        }));
        let popup_limits = Arc::new(Mutex::new(PopupLimits {
            recency: ArrayVec::new(),
            selected: None,
            inspected: None,
            closing: ArrayVec::new(),
            failed: false,
        }));
        if config.headless {
            let limit = config.tab_limit;
            let lru = config.tab_policy == "lru";
            let limits = Arc::clone(&popup_limits);
            browser
                .context
                .on_page(move |page| {
                    let limits = Arc::clone(&limits);
                    async move {
                        // Client-created tabs use new_tab's reservation. Enforce popup limits
                        // immediately, including while a navigation or input action is waiting.
                        if page.is_closed()
                            || page.initializer()["opener"]["guid"].as_str().is_none()
                        {
                            return Ok(());
                        }
                        let pages = page.context()?.pages();
                        let close = {
                            let mut limits = limits.lock().expect("popup limits");
                            if pages
                                .iter()
                                .filter(|candidate| {
                                    !candidate.is_closed()
                                        && !limits
                                            .closing
                                            .iter()
                                            .any(|p| p.guid() == candidate.guid())
                                })
                                .count()
                                <= limit
                            {
                                return Ok(());
                            }
                            let oldest = if lru {
                                limits
                                    .recency
                                    .iter()
                                    .filter(|(candidate, _)| {
                                        !candidate.is_closed()
                                            && candidate.guid() != page.guid()
                                            && !limits
                                                .selected
                                                .as_ref()
                                                .is_some_and(|p| p.guid() == candidate.guid())
                                            && !limits
                                                .inspected
                                                .as_ref()
                                                .is_some_and(|p| p.guid() == candidate.guid())
                                            && !limits
                                                .closing
                                                .iter()
                                                .any(|p| p.guid() == candidate.guid())
                                    })
                                    .min_by_key(|(_, seen)| *seen)
                                    .map(|(page, _)| page.clone())
                            } else {
                                None
                            };
                            let close = oldest.unwrap_or_else(|| page.clone());
                            if limits.closing.try_push(close.clone()).is_err() {
                                limits.failed = true;
                            }
                            close
                        };
                        if close.close().await.is_err() && !close.is_closed() {
                            limits.lock().expect("popup limits").failed = true;
                        }
                        Ok(())
                    }
                })
                .await?;
            let queue = Arc::clone(&responses);
            browser
                .context
                .on_response(move |response| {
                    let queue = Arc::clone(&queue);
                    async move {
                        if let Some(parent) = response.parent()
                            && let Some(request) =
                                parent.as_any().downcast_ref::<playwright_rs::Request>()
                            && request.is_navigation_request()
                            && let Some(frame) = request
                                .frame()
                                .filter(|frame| frame.parent_frame().is_none())
                        {
                            let headers = response.initializer()["headers"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .filter_map(|row| {
                                    Some((row["name"].as_str()?, row["value"].as_str()?))
                                });
                            let mut observed = DocumentResponse::received(
                                response.url(),
                                response.status(),
                                headers,
                            );
                            if observed.status >= 400 {
                                let mut prior = request.redirected_from();
                                for _ in 0..20 {
                                    let Some(request) = prior.take() else { break };
                                    prior = request.redirected_from();
                                    if prior.is_none() {
                                        observed.request_start = document_address(request.url());
                                        break;
                                    }
                                }
                            }
                            let mut queue = queue.lock().expect("response queue");
                            if queue.pending.len() == 128 {
                                queue.overflow = true;
                            } else {
                                queue.pending.push((frame, observed));
                            }
                        }
                        Ok(())
                    }
                })
                .await?;
        }
        let downloads = Downloads::attach(root, &browser.context, config.headless).await?;
        let mut s = Self {
            tabs: (0..config.tab_limit).map(|_| Tab::default()).collect(),
            browser,
            active: 0,
            inspected: None,
            tick: 0,
            session_id: identifier()?,
            evicted: ArrayVec::new(),
            engines: serde_json::from_str(ENGINES)?,
            config,
            artifacts: Artifacts::new(root)?,
            downloads,
            scratch: String::with_capacity(FULL_TEXT_BYTES),
            paused: ArrayVec::new(),
            failure_response: None,
            responses,
            popup_limits,
            effect: "none",
        };
        if s.config.headless {
            s.sync_tabs().await?;
        }
        Ok(s)
    }
    fn drain_responses(&mut self) -> Result<()> {
        let mut responses = self.responses.lock().expect("response queue");
        if responses.overflow {
            return Err(Fault("RESPONSE_LIMIT"));
        }
        // Context events arrive before a new popup is synchronized into the tab table.
        // Match the frame, not its URL, so two tabs on one URL cannot exchange responses.
        responses.pending.retain(|(frame, response)| {
            if let Some(tab) = self.tabs.iter_mut().find(|tab| {
                tab.page.as_ref().is_some_and(|page| {
                    frame
                        .page()
                        .is_some_and(|owner| owner.guid() == page.guid())
                })
            }) {
                let mut network = tab.network.lock().expect("tab network");
                network.1.record(*response);
                if network.2.is_full() {
                    network.2.remove(0);
                }
                network.2.push(*response);
                false
            } else {
                !frame.is_detached() && frame.page().is_none_or(|page| !page.is_closed())
            }
        });
        Ok(())
    }
    fn update_popup_limits(&self) {
        let mut limits = self.popup_limits.lock().expect("popup limits");
        limits.recency.clear();
        for tab in &self.tabs {
            if let Some(page) = &tab.page {
                assert!(
                    !limits.recency.is_full(),
                    "configured tab limit fits the event table"
                );
                limits.recency.push((page.clone(), tab.seen));
            }
        }
        limits.selected = self.tabs[self.active].page.clone();
        limits.inspected = self
            .inspected
            .and_then(|index| self.tabs[index].page.clone());
    }
    async fn sync_tabs(&mut self) -> Result<()> {
        {
            let limits = self.popup_limits.lock().expect("popup limits");
            if limits.failed {
                return Err(Fault("TAB_LIMIT"));
            }
            for tab in &self.tabs {
                if tab
                    .page
                    .as_ref()
                    .is_some_and(|page| limits.closing.iter().any(|p| p.guid() == page.guid()))
                {
                    self.evicted
                        .try_push(tab.id)
                        .map_err(|_| Fault("TAB_LIMIT"))?;
                }
            }
        }
        let mut pages = self.browser.context.pages();
        // This binding includes closed handles in pages(). Limit total churn,
        // but count only live tabs for the user's limit and last-tab behavior.
        if pages.len() > 4096 {
            return Err(Fault("SESSION_LIMIT"));
        }
        pages.retain(|p| !p.is_closed());
        if pages.len() > 64 {
            return Err(Fault("TAB_LIMIT"));
        }
        if pages.is_empty() && !self.browser.context.is_closed() {
            pages.push(self.browser.context.new_page().await?);
        }
        for tab in &mut self.tabs {
            if tab
                .page
                .as_ref()
                .is_some_and(|p| p.is_closed() || !pages.iter().any(|v| v.guid() == p.guid()))
            {
                tab.page = None;
                tab.observations.invalidate();
            }
        }
        for page in pages {
            if page.is_closed()
                || self
                    .tabs
                    .iter()
                    .any(|s| s.page.as_ref().is_some_and(|p| p.guid() == page.guid()))
            {
                continue;
            }
            let index = if let Some(i) = self.tabs.iter().position(|s| s.page.is_none()) {
                i
            } else if self.config.tab_policy == "lru" && self.tabs.len() > 1 {
                let i = self
                    .tabs
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| *i != self.active)
                    .min_by_key(|(_, t)| t.seen)
                    .expect("inactive tab exists")
                    .0;
                self.page(i)?.close().await?;
                self.evicted
                    .try_push(self.tabs[i].id)
                    .map_err(|_| Fault("TAB_LIMIT"))?;
                i
            } else {
                page.close().await?;
                continue;
            };
            self.tick = self.tick.checked_add(1).ok_or(Fault("SESSION_LIMIT"))?;
            let generation = self.tick;
            let tab = &mut self.tabs[index];
            tab.observations.invalidate();
            tab.id.clear();
            write!(tab.id, "t{}-{}", &self.session_id.as_str()[..12], self.tick)
                .expect("tab id fits");
            tab.seen = u64::from(self.tick);
            tab.login_form = false;
            tab.optional_sign_in = false;
            tab.document_pause = None;
            tab.verification = None;
            tab.pending_search = None;
            tab.observed_rule.clear();
            tab.document_ready.clear();
            tab.document_stamp = None;
            *tab.network.lock().expect("tab network state") =
                (generation, DocumentResponse::default(), ArrayVec::new());
            // A late callback from a closed page must not invalidate a reused tab slot.
            let revisions = Arc::clone(&tab.observations.frame_revision);
            *revisions.lock().expect("frame revision") = u64::from(generation) << 32;
            let frame_changed = move |_: playwright_rs::protocol::Frame| {
                let mut revision = revisions.lock().expect("frame revision");
                if *revision >> 32 == u64::from(generation) && (*revision as u32) < u32::MAX {
                    *revision += 1;
                }
                std::future::ready(Ok(()))
            };
            page.on_framenavigated(frame_changed.clone()).await?;
            page.on_frameattached(frame_changed.clone()).await?;
            page.on_framedetached(frame_changed).await?;
            self.downloads.bind_page(index, page.guid(), tab.id);
            tab.page = Some(page);
            self.active = index;
        }
        if self.tabs[self.active].page.is_none()
            && let Some((i, _)) = self
                .tabs
                .iter()
                .enumerate()
                .filter(|(_, t)| t.page.is_some())
                .max_by_key(|(_, t)| t.seen)
        {
            self.active = i;
        }
        self.drain_responses()?;
        self.popup_limits
            .lock()
            .expect("popup limits")
            .closing
            .retain(|page| !page.is_closed());
        self.update_popup_limits();
        Ok(())
    }
    fn selected(&self, p: &Value) -> Result<usize> {
        match p.get("tabId") {
            None if self.tabs[self.active].page.is_some() => Ok(self.active),
            Some(v) => self
                .tabs
                .iter()
                .position(|t| t.page.is_some() && v.as_str() == Some(t.id.as_str()))
                .ok_or(Fault("TAB_NOT_FOUND")),
            _ => Err(Fault("TAB_NOT_FOUND")),
        }
    }
    fn page(&self, i: usize) -> Result<Page> {
        self.tabs[i].page.clone().ok_or(Fault("TAB_NOT_FOUND"))
    }
    fn touch(&mut self, i: usize) -> Result<()> {
        self.tick = self.tick.checked_add(1).ok_or(Fault("SESSION_LIMIT"))?;
        self.active = i;
        self.tabs[i].seen = u64::from(self.tick);
        self.update_popup_limits();
        Ok(())
    }
    fn site_pause(&self, url: &url::Url) -> Option<usize> {
        let host = url.host_str()?;
        self.paused
            .iter()
            .position(|pause| pause.response.restricted_host.as_str() == host)
    }
    fn pause_host(
        &mut self,
        tab_id: ArrayString<24>,
        host: &str,
        fault: Fault,
        mut response: DocumentResponse,
    ) -> Result<()> {
        response.restricted_host =
            ArrayString::from(host).map_err(|_| Fault("INVALID_OBSERVATION"))?;
        let pause = SitePause {
            tab_id,
            fault,
            response,
        };
        if let Some(index) = self
            .paused
            .iter()
            .position(|p| p.response.restricted_host.as_str() == host)
        {
            if self.paused[index].tab_id != tab_id
                || self.paused[index].response.retry_after_s().unwrap_or(0) > 0
            {
                return Err(self.held_site(index));
            }
            self.paused[index] = pause;
            Ok(())
        } else {
            self.paused
                .try_push(pause)
                .map_err(|_| Fault("PAUSE_LIMIT"))
        }
    }
    fn held_site(&mut self, index: usize) -> Fault {
        let pause = &self.paused[index];
        self.failure_response = Some(pause.response);
        // A request blocked before navigation belongs to the tab that observed the pause.
        self.inspected = self.tabs.iter().position(|tab| {
            tab.id == pause.tab_id && tab.page.as_ref().is_some_and(|page| !page.is_closed())
        });
        pause.fault
    }
    async fn inspect(&mut self, i: usize, handback: bool) -> Result<()> {
        // One passive allowance per encounter, not per tool call. Never replay an action.
        for _ in 0..=40 {
            let result = self.read_state(i, handback).await;
            let fault = match result {
                Ok(()) => {
                    if let Some(encounter) = &mut self.tabs[i].verification {
                        encounter.fault = None;
                    }
                    return Ok(());
                }
                Err(fault)
                    if matches!(fault.0, "DOCUMENT_LOADING" | "HANDOFF_NOT_READY")
                        && self.tabs[i].verification.is_some() =>
                {
                    self.tabs[i].observed_rule =
                        ArrayString::from("document-loading").expect("bounded rule");
                    self.tabs[i].document_ready =
                        ArrayString::from("loading").expect("bounded readiness");
                    Fault("VERIFICATION_PENDING")
                }
                Err(fault) => fault,
            };
            if !matches!(fault.0, "VERIFICATION_PENDING" | "CHALLENGE_REQUIRED") {
                if is_pause(fault)
                    && let Some(encounter) = &mut self.tabs[i].verification
                {
                    encounter.failed = true;
                    encounter.fault = Some(fault);
                }
                return Err(fault);
            }
            let tab = &mut self.tabs[i];
            if tab.verification.is_none() {
                tab.verification = Some(Verification::new(fault, tab.observed_rule.as_str())?);
            }
            let encounter = tab.verification.as_mut().expect("encounter created");
            encounter.fault = Some(fault);
            if encounter.failed {
                return Err(Fault("VERIFICATION_FAILED"));
            }
            if encounter.exhausted(
                self.config.verification_actions,
                self.config.verification_timeout,
            ) {
                return Err(Fault("VERIFICATION_EXHAUSTED"));
            }
            if fault.0 != "VERIFICATION_PENDING"
                || encounter.started.elapsed() >= Duration::from_secs(10)
            {
                return Err(fault);
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        Err(Fault("VERIFICATION_PENDING"))
    }
    async fn read_state(&mut self, i: usize, handback: bool) -> Result<()> {
        self.inspected = Some(i);
        self.update_popup_limits();
        self.failure_response = None;
        self.tabs[i].login_form = false;
        self.tabs[i].optional_sign_in = false;
        self.tabs[i].document_pause = None;
        let page = self.page(i)?;
        let tab_id = self.tabs[i].id;
        // A history commit may precede the new document's execution context. Repeat only the
        // read, never the history action. Positive page restrictions take effect immediately.
        let mut reads_left = 8_u8;
        let (url, saved, state, response) = loop {
            let current_url = page.url();
            if current_url == "about:blank" {
                if let Some(saved) = self.paused.iter().position(|pause| pause.tab_id == tab_id) {
                    return Err(self.held_site(saved));
                }
                if self.tabs[i].verification.is_some() {
                    return Err(Fault("DOCUMENT_LOADING"));
                }
                return if handback {
                    Err(Fault("HANDOFF_NOT_READY"))
                } else {
                    Ok(())
                };
            }
            let url = http_url(&current_url).map_err(|_| Fault("PROTECTED_PAGE"))?;
            let saved = self.site_pause(&url).or_else(|| {
                self.paused.iter().position(|pause| {
                    pause.tab_id == tab_id
                        && matches!(pause.fault.0, "CHALLENGE_REQUIRED" | "VERIFICATION_PENDING")
                })
            });
            if let Some(index) = saved {
                let pause = &self.paused[index];
                let verification =
                    matches!(pause.fault.0, "CHALLENGE_REQUIRED" | "VERIFICATION_PENDING");
                if (!handback && !verification)
                    || pause.tab_id != tab_id
                    || pause.response.retry_after_s().unwrap_or(0) > 0
                {
                    return Err(self.held_site(index));
                }
            } else if handback && self.paused.iter().any(|pause| pause.tab_id == tab_id) {
                return Err(Fault("HANDOFF_NOT_READY"));
            }
            match page
                .evaluate::<_, Value>(include_str!("pages/state.js"), None::<&()>)
                .await
            {
                Ok(state) if current_url == page.url() => {
                    self.drain_responses()?;
                    let response = self.tabs[i].response_for(&current_url);
                    if state["ready"] == true
                        || state["rule"] != ""
                        || response.restriction.is_some()
                    {
                        break (url, saved, state, response);
                    }
                }
                Ok(_) => (),
                Err(
                    playwright_rs::Error::ProtocolError(message)
                    | playwright_rs::Error::ServerError(message),
                ) if message.contains("Execution context was destroyed")
                    || message.contains("Cannot find context")
                    || message.contains("no execution context") => {}
                Err(error) => return Err(error.into()),
            }
            reads_left -= 1;
            if reads_left == 0 {
                return Err(Fault("DOCUMENT_LOADING"));
            }
            tokio::time::sleep(Duration::from_millis(80)).await;
        };
        self.tabs[i].document_stamp = state["documentOrigin"]
            .as_f64()
            .filter(|v| v.is_finite())
            .map(|origin| (document_address(url.as_str()), origin.to_bits()));
        self.tabs[i].login_form = state["form"] == true;
        self.tabs[i].optional_sign_in = state["optional"] == true;
        let reason = if state["rule"] == "" && response.restriction.is_some() {
            response.source
        } else {
            state["reason"].as_str().unwrap_or("")
        };
        self.tabs[i].observed_rule =
            ArrayString::from(reason).map_err(|_| Fault("INVALID_OBSERVATION"))?;
        self.tabs[i].document_ready =
            ArrayString::from(state["documentReady"].as_str().unwrap_or(""))
                .map_err(|_| Fault("INVALID_OBSERVATION"))?;
        self.failure_response = Some(response);
        let code = match (response.restriction.map(|f| f.0), state["rule"].as_str()) {
            (Some("RATE_LIMITED"), _) => Some("RATE_LIMITED"),
            (_, Some("ACCESS_DENIED")) => Some("ACCESS_DENIED"),
            (_, Some("VERIFICATION_FAILED")) => Some("VERIFICATION_FAILED"),
            (Some("CHALLENGE_REQUIRED"), _) | (_, Some("CHALLENGE_REQUIRED")) => {
                Some("CHALLENGE_REQUIRED")
            }
            (Some("VERIFICATION_PENDING"), _) | (_, Some("VERIFICATION_PENDING")) => {
                Some("VERIFICATION_PENDING")
            }
            (Some("ACCESS_DENIED"), _) => Some("ACCESS_DENIED"),
            (_, Some("CONSENT_REQUIRED")) => Some("CONSENT_REQUIRED"),
            (Some("AUTH_REQUIRED"), _) | (_, Some("AUTH_REQUIRED")) => Some("AUTH_REQUIRED"),
            (_, Some("CONTENT_LIMIT")) => return Err(Fault("CONTENT_LIMIT")),
            (None, Some("")) => None,
            _ => return Err(Fault("INVALID_OBSERVATION")),
        };
        let document_only = matches!(code, Some("AUTH_REQUIRED" | "CONSENT_REQUIRED"));
        if (handback || saved.is_some()) && (code.is_none() || document_only) {
            if state["ready"] != true {
                return Err(Fault("HANDOFF_NOT_READY"));
            }
            if let Some(index) = saved {
                // Clear the earlier site hold only on this tab. A replacement 401 keeps sign-in
                // mandatory for this document; it is not a denial of other pages on the host.
                let replaced = (200..300).contains(&response.status)
                    || (code == Some("AUTH_REQUIRED") && response.status == 401);
                if self.paused[index].response.restriction.is_some() && !replaced {
                    return Err(self.held_site(index));
                }
                self.paused.swap_remove(index);
            }
        }
        let Some(code) = code else {
            self.failure_response = None;
            return Ok(());
        };
        let fault = Fault(code);
        if document_only {
            self.tabs[i].document_pause = Some(fault);
        } else {
            self.pause_host(tab_id, url.host_str().expect("HTTP host"), fault, response)?;
        }
        Err(fault)
    }
    async fn observation_access(&mut self, index: usize, allow_document_pause: bool) -> Result<()> {
        match self.inspect(index, false).await {
            Err(f) if allow_document_pause && is_pause(f) => Ok(()),
            checked => checked,
        }
    }
    async fn checked_image(
        &mut self,
        index: usize,
        params: &Value,
        allow_document_pause: bool,
    ) -> Result<Value> {
        let revision = self.tabs[index].observations.revision()?;
        self.observation_access(index, allow_document_pause).await?;
        let page = self.page(index)?;
        let (png, mut image) = self.tabs[index].observations.capture(&page, params).await?;
        // Do not save even a private artifact if permission changed while Chrome captured it.
        self.observation_access(index, allow_document_pause).await?;
        if revision != self.tabs[index].observations.revision()? {
            return Err(Fault("STALE_IMAGE"));
        }
        image["path"] = self.artifacts.save(&png, "png")?["path"].take();
        Ok(image)
    }
    async fn metadata(&self, i: usize) -> Result<Value> {
        let page = self.page(i)?;
        let url = page.url();
        let parsed = url::Url::parse(&url).ok();
        let paused = self.tabs[i].document_pause.is_some()
            || parsed.as_ref().and_then(|u| self.site_pause(u)).is_some()
            || self.tabs[i].response_for(&url).restriction.is_some();
        let mut data = json!({"tabId":self.tabs[i].id.as_str(),"selected":i==self.active,"paused":paused,"url":"","title":"","domain":""});
        if !paused && (url == "about:blank" || http_url(&url).is_ok()) {
            let mut title = page.title().await?;
            if let Some((end, _)) = title.char_indices().nth(1000) {
                title.truncate(end);
            }
            data["url"] = json!(url);
            data["title"] = json!(title);
            data["domain"] = json!(parsed.as_ref().map(domain).unwrap_or(""));
        }
        Ok(data)
    }
    async fn new_tab(&mut self) -> Result<usize> {
        if self.tabs.iter().all(|t| t.page.is_some()) {
            if self.config.tab_policy != "lru" {
                return Err(Fault("TAB_LIMIT"));
            }
            let i = self
                .tabs
                .iter()
                .enumerate()
                .filter(|(i, _)| *i != self.active)
                .min_by_key(|(_, t)| t.seen)
                .map(|(i, _)| i)
                .ok_or(Fault("TAB_LIMIT"))?;
            self.page(i)?.close().await?;
            self.evicted
                .try_push(self.tabs[i].id)
                .map_err(|_| Fault("TAB_LIMIT"))?;
        }
        self.browser.context.new_page().await?;
        self.sync_tabs().await?;
        Ok(self.active)
    }
    async fn collect_search(
        &mut self,
        index: usize,
        pending: PendingSearch,
        out: &mut Value,
    ) -> Result<()> {
        let page = self.page(index)?;
        let args = json!({"engine":self.engines[pending.engine], "limit":pending.limit});
        self.inspect(index, false).await?;
        let mut document = self.tabs[index].document_stamp;
        let mut search: Value = page
            .evaluate(include_str!("pages/search.js"), Some(&args))
            .await?;
        // Wait for result readiness, not another request. The outer action deadline still applies.
        for _ in 0..60_u8 {
            if search["kind"] != "fallback" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
            self.inspect(index, false).await?;
            document = self.tabs[index].document_stamp;
            search = page
                .evaluate(include_str!("pages/search.js"), Some(&args))
                .await?;
        }
        self.inspect(index, false).await?;
        let (text, method, fallback_reason) = if matches!(
            search["kind"].as_str(),
            Some("redirect" | "fallback")
        ) {
            let warning = if search["kind"] == "redirect" {
                "The search redirected away from the engine. No fallback engine was used."
            } else {
                "Result markup was not identified. Readable content follows; no second search was sent."
            };
            out["warnings"]
                .as_array_mut()
                .expect("warnings")
                .push(json!(warning));
            observe::readable(&page).await?
        } else {
            let Value::String(text) = search["text"].take() else {
                return Err(Fault("INVALID_OBSERVATION"));
            };
            (text, "engine-dom", None)
        };
        self.inspect(index, false).await?;
        if document != self.tabs[index].document_stamp {
            return Err(Fault("DOCUMENT_LOADING"));
        }
        let source_truncated = search["sourceTruncated"] == true;
        if source_truncated {
            out["warnings"]
                .as_array_mut()
                .expect("warnings")
                .push(json!(
                    "The result count or a result field exceeded its collection limit."
                ));
        }
        // If a snapshot collected the pending search, retain its references and file
        // separately. A snapshot artifact must never be labelled as the search text.
        if out["data"].get("snapshotAttempts").is_some() {
            let mut snapshot = json!({"truncation":out["truncation"].take()});
            for key in ["text", "artifact", "snapshotAttempts"] {
                if let Some(value) = out["data"].as_object_mut().expect("data").remove(key) {
                    snapshot[key] = value;
                }
            }
            out["data"]["snapshot"] = snapshot;
        }
        let data = &mut out["data"];
        data["engine"] = json!(args["engine"]["id"]);
        data["kind"] = search["kind"].take();
        data["results"] = search
            .get_mut("results")
            .map(Value::take)
            .unwrap_or_else(|| json!([]));
        data["method"] = json!(method);
        if let Some(reason) = fallback_reason {
            data["fallbackReason"] = json!(reason);
        }
        if let Some(observed) = search["observedResults"].as_u64() {
            data["observedResults"] = json!(observed);
        }
        let options = json!({"saveOnTruncation":pending.save_on_truncation, "saveArtifact":source_truncated && pending.save_on_truncation});
        out["truncation"] =
            observe::text_result(&text, pending.limit, &options, &mut self.artifacts, data)?;
        out["truncation"]["sourceTruncated"] = json!(source_truncated);
        if source_truncated {
            out["truncation"]["truncated"] = json!(true);
        }
        Ok(())
    }
    pub async fn execute(&mut self, r: &Request) -> Result<Value> {
        // Execute the user's action exactly once. Only observations can be continued below.
        let before = self.downloads.sequence();
        let result = self.perform(r).await;
        let mut out = match result {
            Ok(out) => out,
            Err(fault) if is_pause(fault) => failed(&r.id, fault, self.effect),
            Err(fault) => return Err(fault),
        };
        if !self.config.headless {
            return Ok(out);
        }
        if self.inspected.is_none() && out["status"] == "paused" {
            self.failure_context(&mut out);
        }
        if let Some(index) = self.inspected {
            // Only result collection may continue when its page changes during capture.
            for observation in 0..3_u8 {
                if out["status"] == "ok"
                    && (matches!(r.operation.as_str(), "snapshot" | "screenshot")
                        || r.params.get("verificationId").is_some())
                {
                    let pause = self.tabs[index].document_pause.or_else(|| {
                        self.paused
                            .iter()
                            .find(|p| p.tab_id == self.tabs[index].id)
                            .map(|p| p.fault)
                    });
                    if let Some(fault) = pause {
                        out["status"] = json!("paused");
                        out["code"] = json!(fault.0);
                        out["data"]["message"] = json!(fault.message());
                        out["data"]["pauseScope"] =
                            json!(if matches!(fault.0, "AUTH_REQUIRED" | "CONSENT_REQUIRED") {
                                "document"
                            } else {
                                "site"
                            });
                    }
                }
                if out["status"] == "paused" {
                    self.failure_context(&mut out);
                }
                // A sign-in page may display the address or a one-time code. Only
                // capture it on an explicit screenshot request, never after typing.
                if out["status"] == "paused"
                    && out["code"] != "AUTH_REQUIRED"
                    && out["data"]["image"].is_null()
                {
                    match self.checked_image(index, &json!({}), true).await {
                        Ok(image) => out["data"]["image"] = image,
                        Err(error) => out["warnings"]
                            .as_array_mut()
                            .expect("warnings")
                            .push(json!(error.message())),
                    }
                }
                // Once sign-in or manual handback clears the pause, collect the
                // existing results without submitting the search again.
                let resumed_search = (r.operation == "resume" || r.params.get("signIn").is_some())
                    && out["status"] == "ok"
                    && self.tabs[index].pending_search.is_some();
                if resumed_search
                    || self.tabs[index]
                        .verification
                        .as_ref()
                        .is_some_and(|e| e.fault.is_none())
                {
                    out["status"] = json!("ok");
                    out["code"] = json!("OK");
                    for key in ["message", "pauseScope", "manualPauseRecheck"] {
                        out["data"].as_object_mut().expect("data").remove(key);
                    }
                    if let Some(search) = self.tabs[index].pending_search {
                        match self.collect_search(index, search, &mut out).await {
                            Ok(()) => self.tabs[index].pending_search = None,
                            Err(fault) if is_pause(fault) => {
                                out = failed(&r.id, fault, self.effect);
                                if fault.0 != "AUTH_REQUIRED" {
                                    match self.checked_image(index, &json!({}), true).await {
                                        Ok(image) => out["data"]["image"] = image,
                                        Err(error) => out["warnings"]
                                            .as_array_mut()
                                            .expect("warnings")
                                            .push(json!(error.message())),
                                    }
                                }
                                if self.tabs[index]
                                    .verification
                                    .as_ref()
                                    .is_some_and(|e| e.fault.is_none())
                                {
                                    if observation < 2 {
                                        continue;
                                    }
                                    return Err(Fault("DOCUMENT_LOADING"));
                                }
                            }
                            Err(fault) => return Err(fault),
                        }
                    }
                    if out["status"] == "ok" {
                        if let Some(encounter) = self.tabs[index].verification.take() {
                            out["data"]["challenge"] = encounter.details(
                                self.config.verification_actions,
                                self.config.verification_timeout,
                            );
                        }
                        // Verification completion is an observation, never another navigation.
                        out["data"]["tabId"] = json!(self.tabs[index].id.as_str());
                        out["data"]["tab"] = self.metadata(index).await?;
                        out["data"]["liveTabs"] =
                            json!(self.tabs.iter().filter(|t| t.page.is_some()).count());
                        out["data"]["maxTabs"] = json!(self.tabs.len());
                        out["data"]["selectedTab"] = json!(self.tabs[self.active].id.as_str());
                        if r.operation == "navigate" {
                            out["data"]["url"] = out["data"]["tab"]["url"].clone();
                        }
                    }
                }
                if out["status"] == "paused" {
                    // Capture and result collection can observe a later restriction. Report
                    // that cause instead of retaining the challenge that first paused us.
                    if let Some(fault) = self.tabs[index].document_pause.or_else(|| {
                        self.paused
                            .iter()
                            .find(|pause| pause.tab_id == self.tabs[index].id)
                            .map(|pause| pause.fault)
                    }) {
                        out["code"] = json!(fault.0);
                        out["data"]["message"] = json!(fault.message());
                        out["data"]["pauseScope"] =
                            json!(if matches!(fault.0, "AUTH_REQUIRED" | "CONSENT_REQUIRED") {
                                "document"
                            } else {
                                "site"
                            });
                    }
                    self.failure_context(&mut out);
                    // Never grant input without a current image or after a terminal restriction.
                    if let Some(encounter) = &self.tabs[index].verification {
                        let fault = if encounter.failed {
                            Some(Fault("VERIFICATION_FAILED"))
                        } else if encounter.exhausted(
                            self.config.verification_actions,
                            self.config.verification_timeout,
                        ) {
                            Some(Fault("VERIFICATION_EXHAUSTED"))
                        } else {
                            encounter.fault
                        };
                        if let Some(fault) = fault {
                            // A denial, rate limit or required sign-in retains its own cause.
                            if matches!(
                                out["code"].as_str(),
                                Some(
                                    "CHALLENGE_REQUIRED"
                                        | "VERIFICATION_PENDING"
                                        | "VERIFICATION_EXHAUSTED"
                                )
                            ) {
                                out["code"] = json!(fault.0);
                                out["data"]["message"] = json!(fault.message());
                            }
                        }
                    }
                    if out["data"]["image"]["imageId"].as_str().is_none()
                        && let Some(challenge) = out["data"].get_mut("challenge")
                    {
                        challenge["allowInput"] = json!(false);
                    }
                }
                break;
            }
        }
        // Only tabs list collects all tabs' receipts, including closed popup tabs.
        // Status, handback and failed observations cannot drain another action’s results.
        let list = r.operation == "tabs" && out["data"]["tabs"].is_array();
        if list || (out["status"] == "ok" && (r.is_navigation() || r.operation == "interact")) {
            self.downloads.report(&mut out, list, before).await;
        }
        Ok(out)
    }
    fn site_pauses(&self) -> Value {
        let mut pauses = json!([]);
        for pause in &self.paused {
            let open = self.tabs.iter().any(|tab| {
                tab.id == pause.tab_id && tab.page.as_ref().is_some_and(|page| !page.is_closed())
            });
            pauses.as_array_mut().expect("site pauses").push(json!({
                "tabId":pause.tab_id.as_str(), "host":pause.response.restricted_host.as_str(),
                "code":pause.fault.0, "tabOpen":open, "retryAfterSeconds":pause.response.retry_after_s()
            }));
        }
        pauses
    }
    pub async fn status(&mut self, id: &str) -> Result<Value> {
        let mut out = reply(id);
        out["data"] = json!({
            "running": !self.browser.context.is_closed(),
            "mode": if self.config.headless { "headless" } else { "headed" },
            "release": self.config.release, "appVersion": VERSION,
            "actionTimeoutMs": (self.config.action_timeout * 1000.0).ceil() as u64,
            "navigationTimeoutMs": self.config.navigation_timeout_ms(),
            "collectionTimeoutMs": Request::COLLECTION_MS,
            "capabilities": {
                "piAdapter": 1, "visualInput": 1, "manualMode": true, "boxes": true,
                "visualVerification": 1, "manualPauseRecheck": true, "accountSignIn": 1,
                "searchEngines": ["kagi", "google", "bing", "yahoo", "duckduckgo", "brave"],
                "tabPolicy": ["strict", "lru"]
            },
            "blocker": self.browser.blocker
        });
        if self.config.headless {
            self.sync_tabs().await?;
            out["data"]["selectedTab"] = json!(self.tabs[self.active].id.as_str());
            out["data"]["pausedTabs"] = json!([]);
            out["data"]["sitePauses"] = self.site_pauses();
            for (i, tab) in self.tabs.iter().enumerate() {
                if tab.page.is_some() {
                    let data = self.metadata(i).await?;
                    if data["paused"] == true {
                        out["data"]["pausedTabs"]
                            .as_array_mut()
                            .expect("paused tabs")
                            .push(data);
                    }
                }
            }
        }
        Ok(out)
    }
    async fn perform(&mut self, r: &Request) -> Result<Value> {
        self.effect = "none";
        self.inspected = None;
        self.failure_response = None;
        self.evicted.clear();
        r.validate()?;
        let p = &r.params;
        let mut out = reply(&r.id);
        let op = r.operation.as_str();
        if op == "session_status" {
            return self.status(&r.id).await;
        }
        if op == "close" {
            return Ok(out);
        }
        if op == "manual_open" {
            if self.config.headless {
                return Err(Fault("INVALID_REQUEST"));
            }
            let url = http_url(string(p, "url", 16384)?)?;
            // No navigation listeners, title, snapshot, or page-state inspection during manual access.
            let page = match self
                .browser
                .context
                .pages()
                .into_iter()
                .find(|p| !p.is_closed())
            {
                Some(p) => p,
                None => self.browser.context.new_page().await?,
            };
            self.effect = "unknown";
            if let Err(error) = page
                .goto(
                    url.as_str(),
                    GotoOptions::new()
                        .timeout(Duration::from_millis(self.config.navigation_timeout_ms()))
                        .wait_until(WaitUntil::DomContentLoaded),
                )
                .await
                && !download_navigation(&error)
            {
                return Err(error.into());
            }
            out["effect"] = json!("applied");
            out["data"] = json!({"mode":"headed","running":true});
            return Ok(out);
        }
        if !self.config.headless {
            return Err(Fault("MANUAL_ACCESS"));
        }
        // Explicit handback examines an existing tab. Never create, evict or select a tab for it.
        if op != "resume" {
            self.sync_tabs().await?;
        }
        if op == "resume" && flag(p, "confirmed")? {
            let id = string(p, "tabId", 64)?;
            if !self.tabs.iter().any(|tab| {
                tab.id.as_str() == id && tab.page.as_ref().is_some_and(|page| !page.is_closed())
            }) && let Some(held) = self
                .paused
                .iter()
                .position(|pause| pause.tab_id.as_str() == id)
            {
                if self.paused[held].response.retry_after_s().unwrap_or(0) > 0 {
                    return Err(self.held_site(held));
                }
                self.paused.swap_remove(held);
                out["data"] = json!({"releasedClosedTab":id});
                out["warnings"] = json!([
                    "The user released a restriction whose tab was closed. No page was opened or request repeated."
                ]);
                return Ok(out);
            }
        }
        let mut index = self.selected(p)?;
        let limit = number(p, "maxChars", self.config.text_limit as u64, 1, 100000)? as usize;
        let mut action = p["action"].as_str().unwrap_or(match op {
            "tabs" => "list",
            "navigate" => "goto",
            _ => "",
        });
        let navigation = r.is_navigation();
        // For a list, data.tab and its row in data.tabs must describe the same observation.
        let mut listed_tab = None;
        if navigation {
            let default_engine = &self.config.search_engine;
            let mut engine = None;
            let location = if op == "search" {
                let id = p["engine"].as_str().unwrap_or(default_engine);
                let registry = self.engines.as_array().expect("engine registry");
                let engine_index = registry
                    .iter()
                    .position(|e| e["id"] == id)
                    .ok_or(Fault("INVALID_REQUEST"))?;
                let info = &registry[engine_index];
                let mut url = http_url(info["url"].as_str().expect("engine URL"))?;
                let q = string(p, "query", 32768)?;
                if q.trim().is_empty() || q.chars().count() > 8192 {
                    return Err(Fault("INVALID_REQUEST"));
                }
                url.query_pairs_mut()
                    .append_pair(info["queryParam"].as_str().expect("query key"), q);
                engine = Some(engine_index);
                action = "goto";
                Some(url)
            } else if matches!(action, "goto" | "new") {
                action = "goto";
                Some(http_url(string(p, "url", 16384)?)?)
            } else if matches!(action, "reload" | "back" | "forward") {
                None
            } else {
                return Err(Fault("INVALID_REQUEST"));
            };
            let policy = if op == "tabs" {
                "new"
            } else {
                p["tabPolicy"].as_str().unwrap_or(if op == "search" {
                    "reuse-domain"
                } else {
                    "current"
                })
            };
            if !matches!(policy, "current" | "auto" | "new" | "reuse-domain") {
                return Err(Fault("INVALID_REQUEST"));
            }
            let wait =
                match p["waitUntil"]
                    .as_str()
                    .unwrap_or(if matches!(action, "back" | "forward") {
                        "commit"
                    } else {
                        "domcontentloaded"
                    }) {
                    "commit" => WaitUntil::Commit,
                    "domcontentloaded" => WaitUntil::DomContentLoaded,
                    "load" => WaitUntil::Load,
                    "networkidle" => WaitUntil::NetworkIdle,
                    _ => return Err(Fault("INVALID_REQUEST")),
                };
            let options = GotoOptions::new()
                .timeout(Duration::from_millis(number(
                    p,
                    "timeoutMs",
                    self.config.navigation_timeout_ms(),
                    1,
                    600000,
                )?))
                .wait_until(wait);
            if let Some(url) = location.as_ref() {
                if let Some(paused) = self.site_pause(url) {
                    return Err(self.held_site(paused));
                }
                if p.get("tabId").is_none() {
                    if policy == "new" {
                        index = self.new_tab().await?;
                    } else if matches!(policy, "auto" | "reuse-domain") {
                        let existing = self
                            .tabs
                            .iter()
                            .enumerate()
                            .filter(|(_, t)| {
                                t.page.as_ref().is_some_and(|p| {
                                    url::Url::parse(&p.url())
                                        .is_ok_and(|other| domain(&other) == domain(url))
                                })
                            })
                            .max_by_key(|(_, t)| t.seen)
                            .map(|(i, _)| i);
                        if let Some(i) = existing {
                            index = i;
                        } else if self.page(index)?.url() != "about:blank" {
                            index = self.new_tab().await?;
                        }
                    }
                }
            } else {
                match self.inspect(index, false).await {
                    Err(f)
                        if matches!(action, "back" | "forward")
                            && matches!(f.0, "AUTH_REQUIRED" | "CONSENT_REQUIRED") => {}
                    checked => checked?,
                }
            }
            self.touch(index)?;
            let page = self.page(index)?;
            self.tabs[index].observations.invalidate();
            self.tabs[index].pending_search = engine.map(|engine| PendingSearch {
                engine,
                limit,
                save_on_truncation: flag(p, "saveOnTruncation").unwrap_or(false),
            });
            self.tabs[index].verification = None;
            let revision = self.tabs[index]
                .network
                .lock()
                .expect("tab network state")
                .1
                .revision;
            if revision == u64::MAX {
                return Err(Fault("SESSION_LIMIT"));
            }
            self.effect = "unknown";
            let navigation = match action {
                "goto" => {
                    page.goto(location.as_ref().expect("URL checked").as_str(), options)
                        .await
                }
                "back" => page.go_back(options).await,
                "forward" => page.go_forward(options).await,
                "reload" => page.reload(options).await,
                _ => unreachable!(),
            };
            self.drain_responses()?;
            let response = match navigation {
                Ok(response) => response,
                Err(error) if download_navigation(&error) => {
                    // Chrome handed the request to its download manager. The tab still
                    // shows the previous document; do not snapshot it as the response.
                    self.tabs[index].pending_search = None;
                    self.effect = "applied";
                    out["effect"] = json!(self.effect);
                    out["data"]["downloadStarted"] = json!(true);
                    out["data"]["tabId"] = json!(self.tabs[index].id.as_str());
                    self.browser.check_identity().await?;
                    return Ok(out);
                }
                Err(
                    playwright_rs::Error::ProtocolError(message)
                    | playwright_rs::Error::ServerError(message),
                ) if message.lines().next().is_some_and(|line| {
                    line.split(" at ")
                        .next()
                        .and_then(|reason| reason.split_whitespace().last())
                        == Some("net::ERR_HTTP_RESPONSE_CODE_FAILURE")
                }) =>
                {
                    // Chrome need not commit an empty HTTP error document. Use its main response,
                    // never an old title, old status, iframe or the URL of the previous page.
                    self.inspected = Some(index);
                    let observed = self.tabs[index]
                        .network
                        .lock()
                        .expect("tab network state")
                        .1;
                    let reported_url = message
                        .lines()
                        .next()
                        .and_then(|line| line.split_once(" at "))
                        .and_then(|(_, url)| http_url(url).ok());
                    let expected = location.as_ref().or(reported_url.as_ref());
                    if observed.revision > revision
                        && expected.is_some_and(|url| {
                            let address = document_address(url.as_str());
                            address == observed.address || address == observed.request_start
                        })
                    {
                        self.effect = "applied";
                        self.failure_response = Some(observed);
                        if let Some(fault) = observed.restriction {
                            if fault.0 != "AUTH_REQUIRED" && !observed.restricted_host.is_empty() {
                                self.pause_host(
                                    self.tabs[index].id,
                                    observed.restricted_host.as_str(),
                                    fault,
                                    observed,
                                )?;
                            }
                            return Err(fault);
                        }
                    }
                    return Err(Fault("HTTP_DOCUMENT_REJECTED"));
                }
                Err(error) => return Err(error.into()),
            };
            self.effect = "applied";
            if let Some(response) = response
                && document_address(response.url()) == document_address(&page.url())
            {
                let observed = DocumentResponse::received(
                    response.url(),
                    response.status(),
                    response.headers().iter(),
                );
                self.tabs[index]
                    .network
                    .lock()
                    .expect("tab network state")
                    .1
                    .record(observed);
            }
            self.inspect(index, false).await?;
            if let Some(search) = self.tabs[index].pending_search {
                self.collect_search(index, search, &mut out).await?;
                self.tabs[index].pending_search = None;
            }
        } else if op == "tabs" {
            match action {
                "new" => {
                    index = self.new_tab().await?;
                    self.effect = "applied";
                }
                "close" => {
                    // Keep the persistent browser alive when closing its last page.
                    self.effect = "unknown";
                    if self.tabs.iter().filter(|tab| tab.page.is_some()).count() == 1 {
                        self.browser.context.new_page().await?;
                    }
                    self.page(index)?.close().await?;
                    self.sync_tabs().await?;
                    index = self.active;
                    self.effect = "applied";
                }
                "select" => {
                    self.page(index)?.bring_to_front().await?;
                    self.touch(index)?;
                    self.effect = "applied";
                }
                "list" => {
                    out["data"]["sitePauses"] = self.site_pauses();
                    let rows = &mut out["data"]["tabs"];
                    *rows = json!([]);
                    let rows = rows.as_array_mut().expect("tab list");
                    for (i, tab) in self.tabs.iter().enumerate() {
                        if tab.page.is_some() {
                            let row = self.metadata(i).await?;
                            if i == index {
                                listed_tab = Some(row.clone());
                            }
                            rows.push(row);
                        }
                    }
                }
                _ => return Err(Fault("INVALID_REQUEST")),
            };
        } else {
            let page = self.page(index)?;
            let delay = number(
                p,
                "waitAfterMs",
                0,
                0,
                if op == "screenshot" { 10000 } else { 30000 },
            )?;
            // A delay may replace the page: check permission immediately before capture.
            if op == "screenshot" && delay != 0 {
                tokio::time::sleep(Duration::from_millis(delay)).await;
            }
            if op == "resume" {
                if !flag(p, "confirmed")? {
                    return Err(Fault("INVALID_REQUEST"));
                }
                if page.is_closed() {
                    return Err(Fault("TAB_NOT_FOUND"));
                }
                let tab = &self.tabs[index];
                if tab.document_pause.is_none() && !self.paused.iter().any(|p| p.tab_id == tab.id) {
                    return Err(Fault("NO_PENDING_PAUSE"));
                }
            }
            let sign_in = p.get("signIn");
            let verifying = op == "interact" && p.get("verificationId").is_some();
            if let Some(account) = sign_in {
                // A sign-in form can be optional. A different restriction or a bare
                // HTTP 401 cannot grant access, even with an existing account.
                match self.inspect(index, false).await {
                    Ok(()) | Err(Fault("AUTH_REQUIRED")) => {}
                    Err(fault) => return Err(fault),
                }
                let url = self.tabs[index]
                    .sign_in_origin()
                    .ok_or(Fault("SIGN_IN_TARGET"))?;
                if account["origin"] != url[..url::Position::BeforePath] {
                    return Err(Fault("SIGN_IN_TARGET"));
                }
            } else if verifying {
                let id = string(p, "verificationId", 64)?;
                if self.tabs[index]
                    .verification
                    .as_ref()
                    .is_none_or(|e| e.id.as_str() != id)
                {
                    return Err(Fault("STALE_VERIFICATION"));
                }
                match self.inspect(index, false).await {
                    Ok(()) => {
                        out["data"]["tabId"] = json!(self.tabs[index].id.as_str());
                        return Ok(out);
                    }
                    Err(fault)
                        if fault.0 == "CHALLENGE_REQUIRED"
                            || (fault.0 == "VERIFICATION_PENDING" && action == "wait") => {}
                    Err(fault) => return Err(fault),
                }
                if action != "wait" && p.get("imageId").is_none() {
                    return Err(Fault("STALE_IMAGE"));
                }
            } else if !matches!(op, "snapshot" | "screenshot" | "resume") {
                self.observation_access(index, false).await?;
            }
            // Reading an explicit inactive tab updates recency without changing selection.
            self.tick = self.tick.checked_add(1).ok_or(Fault("SESSION_LIMIT"))?;
            self.tabs[index].seen = u64::from(self.tick);
            self.update_popup_limits();
            match op {
                "resume" => self.inspect(index, true).await?,
                "snapshot" => {
                    let boxes = flag(p, "boxes")?;
                    let mut attempts = 0_u8;
                    for attempt in 1..=3_u8 {
                        // Retry only this read. Each capture must agree with the permission
                        // check that follows it; no input or navigation belongs in this loop.
                        let observed = async {
                            self.observation_access(index, true).await?;
                            let revision = self.tabs[index].observations.revision()?;
                            let captured = self.tabs[index]
                                .observations
                                .snapshot(&page, boxes, &mut self.scratch)
                                .await;
                            self.observation_access(index, true).await?;
                            captured?;
                            if self.tabs[index].observations.revision()? != revision {
                                return Err(Fault("DOCUMENT_LOADING"));
                            }
                            Ok(())
                        }
                        .await;
                        match observed {
                            Ok(()) => {
                                attempts = attempt;
                                break;
                            }
                            Err(fault) => {
                                self.tabs[index].observations.invalidate();
                                self.scratch.clear();
                                if fault.0 != "DOCUMENT_LOADING" || attempt == 3 {
                                    return Err(fault);
                                }
                                tokio::time::sleep(Duration::from_millis(80)).await;
                            }
                        }
                    }
                    assert!(
                        (1..=3).contains(&attempts),
                        "snapshot must complete or return"
                    );
                    out["data"]["snapshotAttempts"] = json!(attempts);
                    out["truncation"] = observe::text_result(
                        &self.scratch,
                        limit,
                        p,
                        &mut self.artifacts,
                        &mut out["data"],
                    )?;
                }
                "extract" => {
                    let document = self.tabs[index].document_stamp;
                    let (text, method, fallback_reason) = observe::readable(&page).await?;
                    let html = if flag(p, "includeHtml")? {
                        let html:Option<String>=page.evaluate("() => {const h=document.documentElement.outerHTML;return h.length<=2000000?'<!doctype html>\\n'+h:null;}",None::<&()>).await?;
                        Some(html.ok_or(Fault("CONTENT_LIMIT"))?)
                    } else {
                        None
                    };
                    self.inspect(index, false).await?;
                    if document != self.tabs[index].document_stamp {
                        return Err(Fault("DOCUMENT_LOADING"));
                    }
                    out["truncation"] = observe::text_result(
                        &text,
                        limit,
                        p,
                        &mut self.artifacts,
                        &mut out["data"],
                    )?;
                    out["data"]["method"] = json!(method);
                    if let Some(reason) = fallback_reason {
                        out["data"]["fallbackReason"] = json!(reason);
                        out["warnings"]
                            .as_array_mut()
                            .expect("warnings")
                            .push(json!(
                                "Article extraction used filtered page text; see fallbackReason."
                            ));
                    }
                    if let Some(html) = html {
                        out["data"]["htmlArtifact"] =
                            self.artifacts.save(html.as_bytes(), "html")?;
                    }
                }
                "screenshot" => {
                    let image = self.checked_image(index, p, true).await?;
                    out["data"]["path"] = json!(image["path"]);
                    out["data"]["image"] = image;
                }
                "interact" => {
                    let visual = p.get("imageId").is_some();
                    let check_optional = self.tabs[index].optional_sign_in
                        && !verifying
                        && matches!(action, "click" | "fill" | "press" | "type" | "key");
                    let obs = &mut self.tabs[index].observations;
                    if visual {
                        obs.check_image(&page, string(p, "imageId", 64)?).await?;
                    }
                    if p.get("selector").is_some() && p.get("ref").is_some() {
                        return Err(Fault("INVALID_REQUEST"));
                    }
                    let locator = if p.get("ref").is_some() {
                        Some(
                            page.locator(obs.resolve(&page, string(p, "ref", 96)?).await?.as_str()),
                        )
                    } else if p.get("selector").is_some() {
                        Some(page.locator(string(p, "selector", 8192)?))
                    } else {
                        None
                    };
                    let point = if matches!(action, "click" | "hover")
                        && (p.get("x").is_some() || p.get("y").is_some())
                    {
                        if locator.is_some() {
                            return Err(Fault("INVALID_REQUEST"));
                        }
                        Some(obs.point(&page, p).await?)
                    } else {
                        None
                    };
                    if sign_in.is_some() || check_optional {
                        // Global `key` uses the focused control even when a caller also
                        // supplied a ref. Check the same target that receives the input.
                        let allowed: bool = if let Some(target) = &locator
                            && action != "key"
                        {
                            let origin = sign_in.map(|account| &account["origin"]);
                            target
                                .evaluate(include_str!("pages/state.js"), origin)
                                .await?
                        } else {
                            assert!(sign_in.is_none(), "sign-in requires a snapshot reference");
                            let hit = match point {
                                Some((x, y)) => json!({"x":x,"y":y}),
                                None => json!({"focused":true}),
                            };
                            page.evaluate(include_str!("pages/state.js"), Some(&hit))
                                .await?
                        };
                        if !allowed {
                            return Err(Fault(if sign_in.is_some() {
                                "SIGN_IN_TARGET"
                            } else {
                                "ACCOUNT_UNKNOWN"
                            }));
                        }
                    }
                    obs.invalidate();
                    if verifying && action != "wait" {
                        let encounter = self.tabs[index]
                            .verification
                            .as_mut()
                            .expect("verified encounter");
                        encounter.actions =
                            encounter.actions.checked_add(1).expect("bounded actions");
                    }
                    self.effect = "unknown";
                    match (action, locator, point) {
                        ("click", Some(loc), _) => loc.click(None).await?,
                        ("hover", Some(loc), _) => loc.hover(None).await?,
                        ("click", _, Some((x, y))) => page.mouse().click(x, y, None).await?,
                        ("hover", _, Some((x, y))) => page.mouse().move_to(x, y, None).await?,
                        ("fill", Some(loc), _) => loc.fill(string(p, "text", 65536)?, None).await?,
                        ("type", Some(loc), _) => {
                            loc.press_sequentially(string(p, "text", 65536)?, None)
                                .await?
                        }
                        ("type", None, _) if visual => {
                            page.keyboard()
                                .type_text(string(p, "text", 65536)?, None)
                                .await?
                        }
                        ("press", Some(loc), _) => loc.press(string(p, "key", 128)?, None).await?,
                        ("key", _, _) => {
                            page.keyboard().press(string(p, "key", 128)?, None).await?
                        }
                        ("scroll", _, _) => {
                            let delta = |k: &str| {
                                p[k].as_f64()
                                    .filter(|v| v.abs() <= 100000.0)
                                    .ok_or(Fault("INVALID_REQUEST"))
                            };
                            page.mouse().wheel(delta("x")?, delta("y")?).await?;
                        }
                        ("wait", _, _) => (),
                        _ => return Err(Fault("INVALID_REQUEST")),
                    };
                    self.effect = if action == "wait" { "none" } else { "applied" };
                    tokio::time::sleep(Duration::from_millis(delay)).await;
                    self.touch(index)?;
                    self.sync_tabs().await?;
                    if !verifying && sign_in.is_none() {
                        index = self.active;
                    }
                    if visual || action == "wait" {
                        out["data"]["image"] =
                            self.checked_image(index, &json!({}), verifying).await?;
                    } else {
                        self.inspect(index, false).await?;
                    }
                }
                _ => return Err(Fault("UNSUPPORTED")),
            }
        }
        if !self.evicted.is_empty() {
            let mut ids = json!([]);
            for id in &self.evicted {
                ids.as_array_mut()
                    .expect("tab ids")
                    .push(json!(id.as_str()));
            }
            out["data"]["closedTabs"] = ids;
        }
        if self.inspected == Some(index)
            && self.tabs[index].login_form
            && self.tabs[index].document_pause.is_none()
        {
            out["data"]["authentication"] = json!({"state": "form-present", "required": false});
            if let Some(url) = self.tabs[index].sign_in_origin() {
                out["data"]["authentication"]["input"] = json!("existing-account");
                out["data"]["authentication"]["origin"] = json!(&url[..url::Position::BeforePath]);
            }
        }
        out["data"]["tab"] = match listed_tab {
            Some(row) => row,
            None => self.metadata(index).await?,
        };
        if navigation {
            out["data"]["url"] = json!(out["data"]["tab"]["url"]);
        }
        out["data"]["tabId"] = json!(self.tabs[index].id.as_str());
        out["data"]["selectedTab"] = json!(self.tabs[self.active].id.as_str());
        out["data"]["liveTabs"] = json!(self.tabs.iter().filter(|t| t.page.is_some()).count());
        out["data"]["maxTabs"] = json!(self.tabs.len());
        out["effect"] = json!(self.effect);
        self.browser.check_identity().await?;
        Ok(out)
    }
}
