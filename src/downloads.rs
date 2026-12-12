//! Retain Chrome attachments independently of the action that started them.
use crate::data::{Artifacts, Fault, Result};
use arrayvec::ArrayString;
use playwright_rs::{BrowserContext, server::channel_owner::ChannelOwner};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{sync::Notify, time::timeout};

const SLOTS: usize = 8;
type TabId = ArrayString<24>;
type PageKey = [u8; 32];

struct Transfer {
    page: PageKey,
    tab: Option<TabId>,
    serial: u64,
    result: Option<Result<Value>>,
}

#[derive(Default)]
struct State {
    // Match driver pages, not URLs or the currently selected tab. A transfer keeps
    // its own tab ID even after the original tab closes and its slot is reused.
    pages: [Option<(PageKey, TabId)>; 20],
    transfers: [Option<Transfer>; SLOTS],
    serial: u64,
    overflow: bool,
}

pub struct Downloads {
    state: Arc<Mutex<State>>,
    completed: Arc<Notify>,
}

impl Downloads {
    pub async fn attach(root: &Path, context: &BrowserContext, headless: bool) -> Result<Self> {
        let artifacts = Arc::new(Mutex::new(Artifacts::new(root)?));
        let downloads = Self {
            state: Arc::default(),
            completed: Arc::default(),
        };
        let state = downloads.state.clone();
        let completed = downloads.completed.clone();
        context
            .on_download(move |download| {
                let state = state.clone();
                let completed = completed.clone();
                let artifacts = artifacts.clone();
                async move {
                    let page: PageKey = Sha256::digest(download.page().guid().as_bytes()).into();
                    let slot = {
                        let mut state = state.lock().expect("download queue");
                        let slot = state.transfers.iter().position(Option::is_none);
                        if let Some(index) = slot {
                            let tab = state
                                .pages
                                .iter()
                                .flatten()
                                .find(|(key, _)| *key == page)
                                .map(|(_, id)| *id);
                            state.serial = state.serial.checked_add(1).expect("download sequence");
                            state.transfers[index] = Some(Transfer {
                                page,
                                tab,
                                serial: state.serial,
                                result: None,
                            });
                        } else {
                            state.overflow = true;
                        }
                        slot
                    };
                    let Some(index) = slot else {
                        let _ = download.cancel().await;
                        return Ok(());
                    };
                    let saved = match timeout(Duration::from_secs(60), download.path()).await {
                        Ok(Ok(Some(path))) => tokio::task::spawn_blocking(move || {
                            artifacts
                                .lock()
                                .expect("download storage")
                                .save_download(&path)
                        })
                        .await
                        .unwrap_or(Err(Fault("FILE_ERROR"))),
                        Ok(_) => Err(Fault("ATTACHMENT_FAILED")),
                        Err(_) => {
                            let _ = download.cancel().await;
                            Err(Fault("ATTACHMENT_FAILED"))
                        }
                    };
                    let mut state = state.lock().expect("download queue");
                    // Manual sessions never send receipts or file metadata to the agent.
                    if !headless {
                        state.transfers[index] = None;
                        return Ok(());
                    }
                    let transfer = state.transfers[index].as_mut().expect("reserved download");
                    assert!(transfer.result.is_none());
                    transfer.result = Some(saved.map(|mut receipt| {
                        let mut name = ArrayString::<256>::new();
                        for ch in download.suggested_filename().chars().take(256) {
                            if ch.is_control()
                                || ch == '/'
                                || ch == '\\'
                                || name.try_push(ch).is_err()
                            {
                                break;
                            }
                        }
                        receipt["suggestedName"] = json!(name.as_str());
                        receipt
                    }));
                    completed.notify_one();
                    Ok(())
                }
            })
            .await?;
        Ok(downloads)
    }

    pub fn bind_page(&self, index: usize, guid: &str, tab: TabId) {
        let page: PageKey = Sha256::digest(guid.as_bytes()).into();
        let mut state = self.state.lock().expect("download queue");
        state.pages[index] = Some((page, tab));
        // A new popup can start downloading before sync_tabs assigns its public ID.
        for transfer in state.transfers.iter_mut().flatten() {
            if transfer.page == page && transfer.tab.is_none() {
                transfer.tab = Some(tab);
            }
        }
    }

    pub fn sequence(&self) -> u64 {
        self.state.lock().expect("download queue").serial
    }

    pub async fn report(&self, output: &mut Value, list: bool, before: u64) {
        let direct = output["data"]["downloadStarted"] == true;
        let tab = output["data"]["tabId"]
            .as_str()
            .and_then(|id| TabId::from(id).ok());
        if !list && tab.is_none() {
            return;
        }
        // Only a navigation explicitly handed to Chrome's download manager may
        // use a brief part of its collection budget. Clicks and polls never wait.
        if direct {
            let _ = timeout(Duration::from_millis(150), async {
                for _ in 0..=SLOTS {
                    let ready = self
                        .state
                        .lock()
                        .expect("download queue")
                        .transfers
                        .iter()
                        .flatten()
                        .any(|t| t.tab == tab && t.serial > before && t.result.is_some());
                    if ready {
                        break;
                    }
                    self.completed.notified().await;
                }
            })
            .await;
        }
        let mut state = self.state.lock().expect("download queue");
        let mut saved = json!([]);
        let mut pending = 0usize;
        let mut announced = false;
        for slot in &mut state.transfers {
            let Some(transfer) = slot else {
                continue;
            };
            if !list && transfer.tab != tab {
                continue;
            }
            let current = direct && transfer.serial > before;
            announced |= current;
            let Some(result) = transfer.result.take() else {
                pending += 1;
                continue;
            };
            match result {
                Ok(mut file) => {
                    if let Some(id) = transfer.tab {
                        file["tabId"] = json!(id.as_str());
                    }
                    saved.as_array_mut().expect("download receipts").push(file);
                }
                Err(error) => {
                    let origin = transfer.tab.as_deref().unwrap_or("unregistered page");
                    output["warnings"]
                        .as_array_mut()
                        .expect("warnings")
                        .push(json!(format_args!(
                            "Download ({origin}): {}",
                            error.message()
                        )));
                    if current {
                        output["status"] = json!("error");
                        output["code"] = json!(error.0);
                        output["data"]["message"] = json!(error.message());
                    }
                }
            }
            *slot = None;
        }
        if !saved.as_array().expect("download receipts").is_empty() {
            output["data"]["downloads"] = saved;
        }
        if state.overflow && (direct || list) {
            output["warnings"]
                .as_array_mut()
                .expect("warnings")
                .push(json!(
                    "Too many concurrent downloads. Excess transfers were cancelled."
                ));
            state.overflow = false;
        } else if direct && !announced {
            // The navigation can finish before the driver's download callback starts.
            pending += 1;
        }
        if pending > 0 {
            output["data"]["pendingDownloads"] = json!(pending);
        }
    }
}
