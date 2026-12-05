//! Async native API. The same CLI as Pi owns the lock, profile and private Chrome.
use crate::{config::Config, data::*, framing::REQUEST_BYTES_MAX, install};
use serde::Serialize;
use serde_json::Value;
use std::fmt::Write;
use std::{io::Cursor, path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BrowserMode {
    Headless,
    Manual,
}

pub struct BrowserSession {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    request: Box<[u8]>,
    response: Box<[u8]>,
    sequence: u64,
    unfinished: bool,
}
impl BrowserSession {
    /// Open the selected native release. Use the CLI `ensure` command for installation.
    pub async fn open(data_dir: &Path) -> Result<Self> {
        Self::open_with_mode(data_dir, BrowserMode::Headless).await
    }
    /// Explicit manual mode uses the same profile and blocks automated observation and input.
    pub async fn open_with_mode(data_dir: &Path, mode: BrowserMode) -> Result<Self> {
        let root = canonicalize(data_dir)?;
        let cfg = Config::load(&root)?;
        if !install::ready(&root, &cfg.release, "")? {
            return Err(Fault("RELEASE_INVALID"));
        }
        let release = root.join("releases").join(cfg.release);
        let mut cmd = Command::new(release.join(PROGRAM));
        cmd.args(["run", "--parent-pipe", "--data-dir"])
            .arg(&root)
            .env("PLAYWRIGHT_DRIVER_PATH", release.join("driver"));
        if mode == BrowserMode::Manual {
            cmd.arg("--headed");
        }
        for key in [
            "NODE_OPTIONS",
            "NODE_PATH",
            "PWDEBUG",
            "CI",
            "GITHUB_ACTIONS",
            "PLAYWRIGHT_NODE_EXE",
            "PLAYWRIGHT_CLI_JS",
        ] {
            cmd.env_remove(key);
        }
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()?;
        let input = child.stdin.take().expect("stdin configured as a pipe");
        let output = BufReader::with_capacity(
            16 * 1024,
            child.stdout.take().expect("stdout configured as a pipe"),
        );
        let mut session = Self {
            child,
            input,
            output,
            request: vec![0; REQUEST_BYTES_MAX + 1].into_boxed_slice(),
            response: vec![0; 2 * 1024 * 1024].into_boxed_slice(),
            sequence: 0,
            unfinished: false,
        };
        let ready = session
            .execute("session_status", &serde_json::json!({}))
            .await?;
        if ready["status"] != "ok" || ready["data"]["running"] != true {
            return Err(Fault("BROWSER_START_FAILED"));
        }
        Ok(session)
    }
    /// Returns the complete schema-v1 reply. Pauses are valid replies. If a
    /// call is cancelled, close this session; never replay the request.
    pub async fn execute(&mut self, operation: &str, params: &Value) -> Result<Value> {
        if self.unfinished {
            return Err(Fault("SESSION_INTERRUPTED"));
        }
        if operation.len() > 32 || !params.is_object() {
            return Err(Fault("INVALID_REQUEST"));
        }
        self.sequence = self.sequence.checked_add(1).ok_or(Fault("SESSION_LIMIT"))?;
        let mut id = arrayvec::ArrayString::<20>::new();
        write!(id, "{}", self.sequence).expect("decimal u64 fits");
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Wire<'a> {
            schema_version: u8,
            id: &'a str,
            operation: &'a str,
            params: &'a Value,
        }
        let mut cursor = Cursor::new(&mut self.request[..REQUEST_BYTES_MAX]);
        serde_json::to_writer(
            &mut cursor,
            &Wire {
                schema_version: 1,
                id: id.as_str(),
                operation,
                params,
            },
        )
        .map_err(|_| Fault("INVALID_REQUEST"))?;
        let bytes = cursor.position() as usize;
        self.request[bytes] = b'\n';
        self.unfinished = true;
        let response = tokio::time::timeout(Duration::from_secs(650), async {
            self.input.write_all(&self.request[..=bytes]).await?;
            self.input.flush().await?;
            let mut used = 0usize;
            for _ in 0..=self.response.len() {
                let chunk = self.output.fill_buf().await?;
                if chunk.is_empty() {
                    return Err(Fault("BACKEND_EXIT"));
                }
                let end = chunk.iter().position(|c| *c == b'\n');
                let count = end.unwrap_or(chunk.len());
                if count > self.response.len() - used {
                    return Err(Fault("PROTOCOL_ERROR"));
                }
                self.response[used..used + count].copy_from_slice(&chunk[..count]);
                used += count;
                self.output.consume(count + usize::from(end.is_some()));
                if end.is_some() {
                    let v: Value = serde_json::from_slice(&self.response[..used])?;
                    if v["id"] != id.as_str() || v["schemaVersion"] != 1 {
                        return Err(Fault("PROTOCOL_ERROR"));
                    }
                    return Ok(v);
                }
            }
            Err(Fault("PROTOCOL_ERROR"))
        })
        .await
        .map_err(|_| Fault("TIMEOUT"))??;
        self.unfinished = false;
        Ok(response)
    }
    pub async fn close(mut self) -> Result<()> {
        self.input.shutdown().await?;
        drop(self.input);
        let exit = tokio::time::timeout(Duration::from_secs(35), self.child.wait())
            .await
            .map_err(|_| Fault("SHUTDOWN_TIMEOUT"))??;
        if !exit.success() {
            return Err(Fault("BACKEND_EXIT"));
        }
        Ok(())
    }
}
