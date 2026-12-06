//! One owned context and one operation in flight. Keep browser handles inside
//! the runtime; do not expose evaluation, CDP, or access to internal pages.
use crate::{
    browser::Browser,
    config::Config,
    data::*,
    observe::{self, Observations, flag, number, string},
};
use arrayvec::{ArrayString, ArrayVec};
use playwright_rs::{GotoOptions, Page, WaitUntil, server::channel_owner::ChannelOwner};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fmt::Write,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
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
        Ok(())
    }
}
pub fn reply(id: &str) -> Value {
    json!({"schemaVersion":1,"id":id,"status":"ok","code":"OK","effect":"none","data":{},"truncation":{"truncated":false},"warnings":[]})
}
pub fn failed(id: &str, fault: Fault, effect: &str) -> Value {
    let mut r = reply(id);
    let pause = matches!(
        fault.0,
        "CHALLENGE_REQUIRED" | "ACCESS_DENIED" | "AUTH_REQUIRED" | "MANUAL_ACCESS"
    );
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
    if fault.0 == "AUTH_REQUIRED" {
        r["data"]["pauseScope"] = json!("document");
    }
    r
}

struct Tab {
    id: ArrayString<24>,
    page: Option<Page>,
    seen: u64,
    observations: Observations,
    login_form: bool,
    document_auth: bool,
    network: Arc<AtomicU64>,
}
impl Default for Tab {
    fn default() -> Self {
        Self {
            id: ArrayString::new(),
            page: None,
            seen: 0,
            observations: Observations::default(),
            login_form: false,
            document_auth: false,
            network: Arc::new(AtomicU64::new(0)),
        }
    }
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
    scratch: String,
    paused: ArrayVec<(ArrayString<253>, Fault), 64>,
    pub effect: &'static str,
}

fn domain(url: &url::Url) -> &str {
    url.host_str()
        .map(|v| psl::domain_str(v).unwrap_or(v))
        .unwrap_or("")
}
fn http_flags(
    status: u16,
    headers: impl Iterator<Item = (impl AsRef<str>, impl AsRef<str>)>,
) -> u32 {
    let mut signal = match status {
        401 => 1,
        403 | 429 => 3,
        _ => 0,
    };
    for (name, value) in headers {
        let key = name.as_ref();
        let value = value.as_ref();
        if (key.eq_ignore_ascii_case("x-amzn-waf-action")
            && matches!(value, "challenge" | "captcha"))
            || (key.eq_ignore_ascii_case("cf-mitigated") && value.eq_ignore_ascii_case("challenge"))
        {
            signal = 2;
            break;
        }
    }
    u32::from(status) | (signal << 16)
}
impl Session {
    pub async fn restart(&mut self, root: &Path) -> Result<()> {
        self.browser.close().await?;
        *self = Self::open(root, self.config.clone()).await?;
        Ok(())
    }
    pub fn failure_context(&self, result: &mut Value) {
        if result["status"] == "paused"
            && self.config.headless
            && let Some(index) = self.inspected
        {
            let tab = &self.tabs[index];
            result["data"]["tabId"] = json!(tab.id.as_str());
            let status = tab.network.load(Ordering::Acquire) & 0xffff;
            if status != 0 {
                result["data"]["httpStatus"] = json!(status);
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
            scratch: String::with_capacity(FULL_TEXT_BYTES),
            paused: ArrayVec::new(),
            effect: "none",
        };
        if s.config.headless {
            s.sync_tabs().await?;
        }
        Ok(s)
    }
    async fn sync_tabs(&mut self) -> Result<()> {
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
            let generation = u64::from(self.tick) << 32;
            let tab = &mut self.tabs[index];
            tab.observations.invalidate();
            tab.id.clear();
            write!(tab.id, "t{}-{}", &self.session_id.as_str()[..12], self.tick)
                .expect("tab id fits");
            tab.seen = u64::from(self.tick);
            tab.login_form = false;
            tab.document_auth = false;
            tab.network.store(generation, Ordering::Release);
            let state = tab.network.clone();
            page.on_response(move |response| {
                let state = state.clone();
                async move {
                    // A subresource status is never the status of the document.
                    if let Some(parent) = response.parent()
                        && let Some(req) = parent.as_any().downcast_ref::<playwright_rs::Request>()
                        && req.is_navigation_request()
                        && req.frame().is_some_and(|f| f.parent_frame().is_none())
                    {
                        let headers = response.initializer()["headers"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|r| Some((r["name"].as_str()?, r["value"].as_str()?)));
                        let flags = http_flags(response.status(), headers);
                        let old = state.load(Ordering::Acquire);
                        if old >> 32 == generation >> 32 {
                            let _ = state.compare_exchange(
                                old,
                                generation | u64::from(flags),
                                Ordering::AcqRel,
                                Ordering::Acquire,
                            );
                        }
                    }
                    Ok(())
                }
            })
            .await?;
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
        Ok(())
    }
    fn site_pause(&self, url: &url::Url) -> Option<Fault> {
        let host = url.host_str()?;
        self.paused
            .iter()
            .find(|(h, _)| h.as_str() == host)
            .map(|(_, f)| *f)
    }
    async fn inspect(&mut self, i: usize) -> Result<()> {
        self.inspected = Some(i);
        self.tabs[i].login_form = false;
        self.tabs[i].document_auth = false;
        let page = self.page(i)?;
        let url = page.url();
        if url == "about:blank" {
            return Ok(());
        }
        let url = http_url(&url).map_err(|_| Fault("PROTECTED_PAGE"))?;
        if let Some(fault) = self.site_pause(&url) {
            return Err(fault);
        }
        let state: Value = page
            .evaluate(include_str!("pages/state.js"), None::<&()>)
            .await?;
        self.tabs[i].login_form = state["form"] == true;
        let flag = (self.tabs[i].network.load(Ordering::Acquire) as u32) >> 16;
        let fault = match (flag, state["rule"].as_str()) {
            (2, _) | (_, Some("CHALLENGE_REQUIRED")) => Fault("CHALLENGE_REQUIRED"),
            (3, _) | (_, Some("ACCESS_DENIED")) => Fault("ACCESS_DENIED"),
            (1, _) | (_, Some("AUTH_REQUIRED")) => {
                self.tabs[i].document_auth = true;
                return Err(Fault("AUTH_REQUIRED"));
            }
            (_, Some("")) => return Ok(()),
            _ => return Err(Fault("INVALID_OBSERVATION")),
        };
        let host = ArrayString::from(url.host_str().expect("http host"))
            .map_err(|_| Fault("INVALID_REQUEST"))?;
        self.paused
            .try_push((host, fault))
            .map_err(|_| Fault("PAUSE_LIMIT"))?;
        Err(fault)
    }
    async fn metadata(&self, i: usize) -> Result<Value> {
        let page = self.page(i)?;
        let url = page.url();
        let parsed = url::Url::parse(&url).ok();
        let paused = self.tabs[i].document_auth
            || parsed.as_ref().and_then(|u| self.site_pause(u)).is_some()
            || (self.tabs[i].network.load(Ordering::Acquire) as u32) >> 16 != 0;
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
    pub async fn execute(&mut self, r: &Request) -> Result<Value> {
        self.effect = "none";
        self.inspected = None;
        self.evicted.clear();
        r.validate()?;
        let p = &r.params;
        let mut out = reply(&r.id);
        let op = r.operation.as_str();
        if op == "session_status" {
            out["data"] = json!({"running":!self.browser.context.is_closed(),"mode":if self.config.headless{"headless"}else{"headed"},"release":self.config.release,"appVersion":VERSION,"actionTimeoutMs":(self.config.action_timeout*1000.0) as u64,"capabilities":{"piAdapter":1,"visualInput":1,"manualMode":true,"boxes":true,"visualVerification":0,"searchEngines":["kagi","google","bing","yahoo","duckduckgo","brave"],"tabPolicy":["strict","lru"]},"blocker":self.browser.blocker});
            return Ok(out);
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
            page.goto(
                url.as_str(),
                GotoOptions::new().wait_until(WaitUntil::DomContentLoaded),
            )
            .await?;
            out["effect"] = json!("applied");
            out["data"] = json!({"mode":"headed","running":true});
            return Ok(out);
        }
        if !self.config.headless {
            return Err(Fault("MANUAL_ACCESS"));
        }
        self.sync_tabs().await?;
        let mut index = self.selected(p)?;
        let limit = number(p, "maxChars", self.config.text_limit as u64, 1, 100000)? as usize;
        let mut action = p["action"].as_str().unwrap_or(match op {
            "tabs" => "list",
            "navigate" => "goto",
            _ => "",
        });
        let navigation = op == "navigate"
            || op == "search"
            || (op == "tabs" && action == "new" && p.get("url").is_some());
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
                    (self.config.navigation_timeout * 1000.0) as u64,
                    1,
                    600000,
                )?))
                .wait_until(wait);
            if let Some(url) = location.as_ref() {
                if let Some(f) = self.site_pause(url) {
                    return Err(f);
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
                self.inspect(index).await?;
            }
            self.touch(index)?;
            let page = self.page(index)?;
            self.tabs[index].observations.invalidate();
            self.effect = "unknown";
            let response = match action {
                "goto" => {
                    page.goto(location.expect("URL checked").as_str(), options)
                        .await?
                }
                "back" => page.go_back(options).await?,
                "forward" => page.go_forward(options).await?,
                "reload" => page.reload(options).await?,
                _ => unreachable!(),
            };
            self.effect = "applied";
            if let Some(response) = response {
                let network = &self.tabs[index].network;
                let old = network.load(Ordering::Acquire);
                network.store(
                    (old & !u64::from(u32::MAX))
                        | u64::from(http_flags(response.status(), response.headers().iter())),
                    Ordering::Release,
                );
            }
            self.inspect(index).await?;
            if let Some(engine_index) = engine {
                let args = json!({"engine": self.engines[engine_index], "limit": limit});
                let mut search: Value = page
                    .evaluate(include_str!("pages/search.js"), Some(&args))
                    .await?;
                for _ in 0..10 {
                    if search["kind"] != "fallback" {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    self.inspect(index).await?;
                    search = page
                        .evaluate(include_str!("pages/search.js"), Some(&args))
                        .await?;
                }
                self.inspect(index).await?;
                let (text, method) = if matches!(
                    search["kind"].as_str(),
                    Some("redirect" | "fallback")
                ) {
                    out["warnings"] = json!([
                        "Result markup was not identified. Readable content follows; no second search was sent."
                    ]);
                    observe::readable(&page).await?
                } else {
                    let Value::String(text) = search["text"].take() else {
                        return Err(Fault("INVALID_OBSERVATION"));
                    };
                    (text, "engine-dom")
                };
                if search["sourceTruncated"] == true {
                    out["warnings"]
                        .as_array_mut()
                        .expect("warning list")
                        .push(json!(
                            "The engine returned more results than the collection limit."
                        ));
                }
                let data = &mut out["data"];
                data["engine"] = json!(args["engine"]["id"]);
                data["kind"] = search["kind"].take();
                data["results"] = search
                    .get_mut("results")
                    .map(Value::take)
                    .unwrap_or_else(|| json!([]));
                data["method"] = json!(method);
                out["truncation"] =
                    observe::text_result(&text, limit, p, &mut self.artifacts, data)?;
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
            let guard = self.inspect(index).await;
            if !(matches!(op, "snapshot" | "screenshot")
                && guard.as_ref().is_err_and(|e| e.0 == "AUTH_REQUIRED"))
            {
                guard?;
            }
            let delay = number(
                p,
                "waitAfterMs",
                0,
                0,
                if op == "screenshot" { 10000 } else { 30000 },
            )?;
            match op {
                "resume" => {
                    if !flag(p, "confirmed")? {
                        return Err(Fault("INVALID_REQUEST"));
                    }
                }
                "snapshot" => {
                    self.tabs[index]
                        .observations
                        .snapshot(&page, flag(p, "boxes")?, &mut self.scratch)
                        .await?;
                    out["truncation"] = observe::text_result(
                        &self.scratch,
                        limit,
                        p,
                        &mut self.artifacts,
                        &mut out["data"],
                    )?;
                }
                "extract" => {
                    let (text, method) = observe::readable(&page).await?;
                    self.inspect(index).await?;
                    out["truncation"] = observe::text_result(
                        &text,
                        limit,
                        p,
                        &mut self.artifacts,
                        &mut out["data"],
                    )?;
                    out["data"]["method"] = json!(method);
                    if flag(p, "includeHtml")? {
                        let html:Option<String>=page.evaluate("() => {const h=document.documentElement.outerHTML;return h.length<=2000000?'<!doctype html>\\n'+h:null;}",None::<&()>).await?;
                        let html = html.ok_or(Fault("CONTENT_LIMIT"))?;
                        out["data"]["htmlArtifact"] =
                            self.artifacts.save(html.as_bytes(), "html")?;
                    }
                }
                "screenshot" => {
                    tokio::time::sleep(Duration::from_millis(delay)).await;
                    let image = self.tabs[index]
                        .observations
                        .capture(&page, p, &mut self.artifacts)
                        .await?;
                    out["data"]["path"] = json!(image["path"]);
                    out["data"]["image"] = image;
                }
                "interact" => {
                    let visual = p.get("imageId").is_some();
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
                    obs.invalidate();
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
                    index = self.active;
                    self.inspect(index).await?;
                    if visual || action == "wait" {
                        let after = self.page(index)?;
                        out["data"]["image"] = self.tabs[index]
                            .observations
                            .capture(&after, &json!({}), &mut self.artifacts)
                            .await?;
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
            && !self.tabs[index].document_auth
        {
            out["data"]["authentication"] = json!({"state": "form-present", "required": false});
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
        Ok(out)
    }
}
