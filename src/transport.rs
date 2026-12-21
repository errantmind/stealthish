//! The foreground JSON-lines transport. An interrupted action is never replayed.
use crate::{
    config::Config,
    data::*,
    framing::RequestReader,
    observe::OBSERVATION_LIMIT,
    ownership::ProfileLock,
    session::{Request, Session, failed, reply},
};
use serde_json::Value;
use std::{
    io::{BufWriter, Stdout, Write},
    path::Path,
    time::Duration,
};
use tokio::sync::{mpsc, oneshot};

fn emit(writer: &mut BufWriter<Stdout>, response: &Value) -> Result<()> {
    serde_json::to_writer(&mut *writer, response)?;
    writer.write_all(b"\n")?;
    writer.flush()?;
    Ok(())
}

pub async fn run(
    root: &Path,
    config: Config,
    parent_pipe: bool,
    _owner: &ProfileLock,
) -> Result<()> {
    let mut output = BufWriter::with_capacity(64 * 1024, std::io::stdout());
    let (sender, mut requests) = mpsc::channel::<Result<Request>>(1);
    let (reader_lifetime, mut disconnected) = oneshot::channel::<()>();
    // A blocking reader also works with Windows anonymous pipes. In parent-pipe
    // mode EOF is cancellation, including while Chrome is still starting.
    std::thread::Builder::new()
        .name("browser-stdin".into())
        .spawn(move || {
            let _lifetime = reader_lifetime;
            let mut reader = RequestReader::new(std::io::stdin().lock());
            for _ in 0..1_000_000 {
                let frame = match reader.read_request() {
                    Ok(Some(text)) => {
                        serde_json::from_str(text).map_err(|_| Fault("INVALID_REQUEST"))
                    }
                    Ok(None) => return,
                    Err(_) => Err(Fault("INVALID_REQUEST")),
                };
                let invalid = frame.is_err();
                if sender.blocking_send(frame).is_err() || invalid {
                    return;
                }
            }
            let _ = sender.blocking_send(Err(Fault("SESSION_LIMIT")));
        })?;
    #[cfg(unix)]
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let exit = async {
        #[cfg(unix)]
        tokio::select! { _ = tokio::signal::ctrl_c() => (), _ = terminate.recv() => () }
        #[cfg(windows)]
        let _ = tokio::signal::ctrl_c().await;
    };
    tokio::pin!(exit);
    let mut session = tokio::select! {
        _ = &mut exit => return Err(Fault("CANCELLED")),
        _ = &mut disconnected, if parent_pipe => return Ok(()),
        opened = Session::open(root, config.clone()) => opened?,
    };
    let result = async {
        for _ in 0..1_000_000 {
            let next = tokio::select! {
                _ = &mut exit => return Ok(()),
                next = requests.recv() => next,
            };
            let Some(next) = next else {return Ok(());};
            let request = match next {
                Ok(request) => request,
                Err(error) => {
                    emit(&mut output, &failed("", error, "none"))?;
                    return Err(error);
                }
            };
            if let Err(error) = request.validate() {
                emit(&mut output, &failed(&request.id, error, "none"))?;
                continue;
            }
            if request.operation == "close" {
                emit(&mut output, &reply(&request.id))?;
                return Ok(());
            }
            let restart = request.operation == "restart";
            if restart && (!config.headless || request.params["acknowledgeStateLoss"] != true) {
                emit(&mut output, &failed(&request.id, Fault("INVALID_REQUEST"), "none"))?;
                continue;
            }
            // The driver owns the action deadline. The watchdog must also allow the
            // requested passive wait and time for the driver to clean up and reply.
            let delay_ms = request.params["waitAfterMs"].as_u64().unwrap_or(0).min(30_000);
            let mut limit_ms = config.action_timeout_ms() + delay_ms + 5_000;
            if request.is_navigation() {
                let navigation_ms = request.params["timeoutMs"].as_u64()
                    .unwrap_or_else(|| config.navigation_timeout_ms()).min(600_000);
                limit_ms = limit_ms.max(navigation_ms + Request::COLLECTION_MS);
            }
            // One budget for all attempts, permission checks and validation. A
            // requested delay is separate. Never shorten navigation or input here.
            let passive = match request.operation.as_str() {
                "snapshot" | "screenshot" | "extract" | "session_status" | "resume" => true,
                "tabs" => request.params["action"].as_str().unwrap_or("list") == "list",
                "interact" => request.params["action"] == "wait",
                _ => false,
            };
            let watchdog = Duration::from_millis(limit_ms);
            let observation = OBSERVATION_LIMIT + Duration::from_millis(delay_ms);
            let (limit, expired) = if passive && observation <= watchdog {
                (observation, Fault("OBSERVATION_TIMEOUT"))
            } else {
                (watchdog, Fault("TIMEOUT"))
            };
            session.effect = if restart {"unknown"} else {"none"};
            let operation = async {
                if !restart {return session.execute(&request).await;}
                session.restart(root).await?;
                let mut result = session.status(&request.id).await?;
                result["effect"] = serde_json::json!("applied");
                result["warnings"] = serde_json::json!(["The browser restarted. Previous tabs, images, and references are no longer available."]);
                Ok(result)
            };
            let (outcome, interrupted) = tokio::select! {
                biased;
                _ = &mut exit => (Err(Fault("CANCELLED")), true),
                other = requests.recv(), if parent_pipe => {
                    (Err(if other.is_none() {Fault("CANCELLED")} else {Fault("PIPELINED_REQUEST")}), true)
                },
                result = tokio::time::timeout(limit, operation) => match result {
                    Ok(result) => (result, false),
                    // Never drop an unacknowledged action and keep accepting input.
                    // Once the driver has replied, a delayed observation is safe to abandon.
                    Err(_) => (Err(expired), session.effect == "unknown"),
                },
            };
            match outcome {
                Ok(response) => emit(&mut output, &response)?,
                Err(fault) => {
                    let closing = restart || interrupted || fault.0 == "DRIVER_DISCONNECTED"
                        || session.browser.context.is_closed();
                    let mut response = failed(&request.id, fault, session.effect);
                    session.failure_context(&mut response);
                    let data = &mut response["data"];
                    data["operation"] = serde_json::json!(request.operation);
                    // No per-step logging or page contents. Only deadline failures
                    // need a phase, including failed reads after a completed action.
                    let phase = match fault.0 {
                        "PAGE_UNRESPONSIVE" => Some("inspection"),
                        "TARGET_NOT_READY" => Some("target"),
                        "EXTRACTION_TIMEOUT" => Some("extraction"),
                        "SNAPSHOT_TIMEOUT" => Some("snapshot"),
                        "SCREENSHOT_TIMEOUT" => Some("screenshot"),
                        "OBSERVATION_TIMEOUT" => Some("observation"),
                        "TIMEOUT" if request.is_navigation() && session.effect == "unknown" => Some("navigation"),
                        "TIMEOUT" if request.operation == "interact" && session.effect == "unknown" => Some("input"),
                        "TIMEOUT" => Some("operation"),
                        _ => None,
                    };
                    if let Some(phase) = phase {
                        data["phase"] = serde_json::json!(phase);
                    }
                    if let Some(action @ ("fill" | "type" | "key" | "press" | "click" | "hover" | "scroll" | "wait"
                        | "back" | "forward" | "reload" | "goto" | "new" | "close" | "select" | "list")) = request.params["action"].as_str() {
                        data["action"] = serde_json::json!(action);
                    }
                    data["sessionPreserved"] = serde_json::json!(!closing);
                    emit(&mut output, &response)?;
                    if closing {return Ok(());}
                }
            }
        }
        Err(Fault("SESSION_LIMIT"))
    }.await;
    let closed = session.browser.close().await;
    result.and(closed)
}
