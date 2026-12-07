//! Check both ends of one allowed and one blocked request. The HTTP listener exists
//! only for startup. A speculative Chrome connection must not delay its shutdown.
use crate::data::{Fault, Result, identifier};
use arrayvec::ArrayString;
use playwright_rs::Page;
use std::{
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::oneshot,
    task::JoinSet,
};

const DOCUMENT: u8 = 1;
const ALLOWED: u8 = 2;
const BLOCKED: u8 = 4;

async fn respond(mut socket: TcpStream, token: ArrayString<32>, receipts: Arc<AtomicU8>) {
    let mut header = [0u8; 8192];
    let mut used = 0;
    while used < header.len() {
        let Ok(size) = socket.read(&mut header[used..]).await else {
            return;
        };
        if size == 0 {
            return;
        }
        used += size;
        if !header[..used].windows(4).any(|bytes| bytes == b"\r\n\r\n") {
            continue;
        }
        let Some(path) = str::from_utf8(&header[..used])
            .ok()
            .and_then(|h| h.lines().next())
            .and_then(|line| line.strip_prefix("GET "))
            .and_then(|line| line.split_once(' '))
            .map(|(p, _)| p)
        else {
            return;
        };
        let script = |prefix| {
            path.strip_prefix(prefix)
                .and_then(|p| p.strip_suffix(".js"))
                == Some(token.as_str())
        };
        let (hit, response) = if path.strip_prefix('/') == Some(token.as_str()) {
            (
                DOCUMENT,
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n<!doctype html><title>Filtering check</title>",
            )
        } else if script("/allowed/") || script("/ads/!rotator/") {
            (
                if script("/allowed/") {
                    ALLOWED
                } else {
                    BLOCKED
                },
                "HTTP/1.1 200 OK\r\nContent-Type: application/javascript\r\nCache-Control: no-store\r\nConnection: close\r\n\r\nvoid 0;",
            )
        } else {
            (
                0,
                "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            )
        };
        // Count the request even if Chrome closes the socket before the reply.
        receipts.fetch_or(hit, Ordering::Release);
        let _ = socket.write_all(response.as_bytes()).await;
        let _ = socket.shutdown().await;
        return;
    }
}

/// Use the same loopback server for identity calibration and effective filtering.
pub async fn check(page: &Page, filtering: bool) -> Result<serde_json::Value> {
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
    let port = listener.local_addr()?.port();
    let token = identifier()?;
    let receipts = Arc::new(AtomicU8::new(0));
    let (stop, mut stopped) = oneshot::channel::<()>();
    let browse = async {
        page.goto(&format!("http://127.0.0.1:{port}/{token}"), None)
            .await?;
        let identity: serde_json::Value = page.evaluate(
            "async () => ({userAgent:navigator.userAgent,platform:navigator.platform,clientHints:await navigator.userAgentData.getHighEntropyValues(['architecture','bitness','model','platformVersion','fullVersionList','uaFullVersion','wow64','formFactors'])})",
            None::<&()>,
        ).await?;
        if filtering {
            let paths = [
                format!("/allowed/{token}.js"),
                format!("/ads/!rotator/{token}.js"),
            ];
            let fetched: [bool; 2] = page.evaluate(
                "paths => Promise.all(paths.map(async path => { try { return (await fetch(path,{cache:'no-store'})).ok; } catch { return false; } }))",
                Some(&paths),
            ).await?;
            if fetched != [true, false] {
                return Err(Fault("BLOCKER_UNAVAILABLE"));
            }
        }
        let _ = stop.send(());
        Ok(identity)
    };
    let serve = async {
        let mut pending = JoinSet::new();
        for _ in 0..64 {
            tokio::select! {
                biased;
                _ = &mut stopped => return Ok(()),
                Some(result) = pending.join_next(), if !pending.is_empty() => {
                    result.map_err(|_| Fault("BLOCKER_UNAVAILABLE"))?;
                },
                accepted = listener.accept() => {
                    if pending.len() == 12 {return Err(Fault("BLOCKER_UNAVAILABLE"));}
                    let (socket, _) = accepted?;
                    let seen = Arc::clone(&receipts);
                    pending.spawn(async move {
                        let _ = tokio::time::timeout(Duration::from_secs(2), respond(socket, token, seen)).await;
                    });
                }
            }
        }
        Err(Fault("BLOCKER_UNAVAILABLE"))
    };
    let (identity, ()) = tokio::try_join!(browse, serve)?;
    let expected = if filtering {
        DOCUMENT | ALLOWED
    } else {
        DOCUMENT
    };
    if receipts.load(Ordering::Acquire) != expected {
        return Err(Fault("BLOCKER_UNAVAILABLE"));
    }
    Ok(identity)
}
