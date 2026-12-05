//! The foreground JSON-lines transport. An interrupted action is never replayed.
use crate::{
    config::Config,
    data::*,
    framing::RequestReader,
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
            let navigation_ms = request.params["timeoutMs"].as_u64().unwrap_or(0).min(600_000);
            let limit = Duration::from_secs_f64(config.action_timeout).max(Duration::from_millis(navigation_ms));
            session.effect = if restart {"unknown"} else {"none"};
            let operation = async {
                if !restart {return session.execute(&request).await;}
                session.restart(root).await?;
                let mut result = reply(&request.id);
                result["effect"] = serde_json::json!("applied");
                Ok(result)
            };
            let outcome = tokio::select! {
                biased;
                _ = &mut exit => Err(Fault("CANCELLED")),
                other = requests.recv(), if parent_pipe => {
                    Err(if other.is_none() {Fault("CANCELLED")} else {Fault("PIPELINED_REQUEST")})
                },
                result = tokio::time::timeout(limit, operation) => result.unwrap_or(Err(Fault("TIMEOUT"))),
            };
            match outcome {
                Ok(response) => emit(&mut output, &response)?,
                Err(fault) => {
                    let mut response = failed(&request.id, fault, session.effect);
                    session.failure_context(&mut response);
                    emit(&mut output, &response)?;
                    if restart || matches!(fault.0, "CANCELLED" | "TIMEOUT" | "PIPELINED_REQUEST") {return Ok(());}
                }
            }
        }
        Err(Fault("SESSION_LIMIT"))
    }.await;
    let closed = session.browser.close().await;
    result.and(closed)
}
