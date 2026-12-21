//! Bounded observations and their lifetimes. No arbitrary page scripts on the wire.
use crate::data::*;
use arrayvec::{ArrayString, ArrayVec};
use playwright_rs::{
    Animations, Caret, Page, Scale, ScreenshotClip, ScreenshotOptions,
    protocol::{AriaSnapshotMode, AriaSnapshotOptions},
};
use serde_json::{Value, json};
use std::{
    fmt::Write,
    sync::{Arc, Mutex},
    time::Duration,
};

pub(crate) const INSPECT_LIMIT: Duration = Duration::from_secs(5);
pub(crate) const CAPTURE_LIMIT: Duration = Duration::from_secs(10);
pub(crate) const OBSERVATION_LIMIT: Duration = Duration::from_secs(15);

// Only passive reads may be abandoned. In particular, do not wrap native
// input here: the driver must acknowledge it and release any held keys first.
pub(crate) async fn bounded<T>(
    limit: Duration,
    failure: &'static str,
    read: impl Future<Output = Result<T>>,
) -> Result<T> {
    assert!(!limit.is_zero() && limit <= OBSERVATION_LIMIT);
    match tokio::time::timeout(limit, read).await {
        Err(_) | Ok(Err(Fault("TIMEOUT"))) => Err(Fault(failure)),
        Ok(result) => result,
    }
}

pub fn number(p: &Value, key: &str, default: u64, min: u64, max: u64) -> Result<u64> {
    match p.get(key) {
        None => Ok(default),
        Some(v) => v
            .as_u64()
            .filter(|n| (min..=max).contains(n))
            .ok_or(Fault("INVALID_REQUEST")),
    }
}
pub fn flag(p: &Value, key: &str) -> Result<bool> {
    match p.get(key) {
        None => Ok(false),
        Some(v) => v.as_bool().ok_or(Fault("INVALID_REQUEST")),
    }
}
pub fn string<'a>(p: &'a Value, key: &str, max: usize) -> Result<&'a str> {
    p[key]
        .as_str()
        .filter(|s| s.len() <= max && !s.contains('\0'))
        .ok_or(Fault("INVALID_REQUEST"))
}

// Keep JSON escaping for page-provided strings, and never grow the session's
// scratch buffer. A row that does not fit is discarded with its reference.
struct AriaText<'a>(&'a mut String);
impl Write for AriaText<'_> {
    fn write_str(&mut self, text: &str) -> std::fmt::Result {
        if text.len() > FULL_TEXT_BYTES - self.0.len() {
            return Err(std::fmt::Error);
        }
        self.0.push_str(text);
        Ok(())
    }
}
impl AriaText<'_> {
    fn row(&mut self, node: &Value, role: &str, depth: usize, reference: &str) -> std::fmt::Result {
        write!(self, "{:width$}- {role}", "", width = depth * 2)?;
        if node.is_string() {
            return writeln!(self, ": {node}");
        }
        if let Some(name) = node.get("name") {
            write!(self, " {name}")?;
        }
        for key in [
            "checked",
            "disabled",
            "readOnly",
            "expanded",
            "active",
            "invalid",
            "level",
            "pressed",
            "selected",
            "ariaHidden",
        ] {
            if let Some(value) = node.get(key) {
                let label = match key {
                    "readOnly" => "readonly",
                    "ariaHidden" => "aria-hidden",
                    other => other,
                };
                if value == true {
                    write!(self, " [{label}]")?;
                } else if let Some(state) = value.as_str() {
                    write!(self, " [{label}={state}]")?;
                } else {
                    write!(self, " [{label}={value}]")?;
                }
            }
        }
        if !reference.is_empty() {
            write!(self, " [ref={reference}]")?;
        }
        if node["cursor"] == "pointer" {
            self.write_str(" [cursor=pointer]")?;
        }
        if let Some(rect) = node.get("box") {
            write!(
                self,
                " [box={},{},{},{}]",
                rect["x"], rect["y"], rect["width"], rect["height"]
            )?;
        }
        if role == "iframe" {
            if !node["children"]
                .as_array()
                .is_some_and(|items| !items.is_empty())
            {
                self.write_str(" [no frame content returned]")?;
            } else if node.get("box").is_some() {
                self.write_str(" [child boxes frame-local]")?;
            }
            // The parent document's fallback text is not the loaded frame.
            return self.write_char('\n');
        }
        if node["redacted"] == true {
            return self.write_str(" [value omitted]\n");
        }
        for key in ["placeholder", "value", "url"] {
            if let Some(value) = node.get(key) {
                write!(self, " [{key}={value}]")?;
            }
        }
        if let Some(text) = node.get("text") {
            write!(self, ": {text}")?;
        }
        self.write_char('\n')
    }
}

pub struct Observations {
    generation: ArrayString<32>,
    nonce: ArrayString<32>,
    references: Vec<ArrayString<48>>,
    document: Option<Value>,
    pub(crate) frame_revision: Arc<Mutex<u64>>,
    document_revision: u64,
    image_revision: u64,
    image: Option<(ArrayString<32>, Value, [f64; 4], u32, u32)>,
}
impl Default for Observations {
    fn default() -> Self {
        Self {
            generation: ArrayString::new(),
            nonce: ArrayString::new(),
            references: Vec::with_capacity(8192),
            document: None,
            frame_revision: Arc::new(Mutex::new(0)),
            document_revision: 0,
            image_revision: 0,
            image: None,
        }
    }
}
impl Observations {
    pub(crate) fn revision(&self) -> Result<u64> {
        let revision = *self.frame_revision.lock().expect("frame revision");
        if revision as u32 == u32::MAX {
            return Err(Fault("SESSION_LIMIT"));
        }
        Ok(revision)
    }
    pub fn invalidate(&mut self) {
        self.generation.clear();
        self.nonce.clear();
        self.references.clear();
        self.document = None;
        self.image = None;
    }
    // Reads of the same document coexist. Only replacement of the document, a
    // frame change, or an action retires the entire generation.
    pub async fn begin(&mut self, page: &Page) -> Result<()> {
        let revision = self.revision()?;
        let stamp: Value = page
            .evaluate(DOCUMENT, None::<&()>)
            .await
            .map_err(snapshot_fault)?;
        if self.document.as_ref() != Some(&stamp) || self.document_revision != revision {
            self.invalidate();
            self.document_revision = revision;
            self.document = Some(stamp);
            self.generation = identifier()?;
        }
        Ok(())
    }
    pub async fn same_document(&self, page: &Page) -> Result<bool> {
        let stamp: Value = page
            .evaluate(DOCUMENT, None::<&()>)
            .await
            .map_err(snapshot_fault)?;
        Ok(self.document.as_ref() == Some(&stamp))
    }
    pub fn same_frames(&self) -> Result<bool> {
        Ok(self.revision()? == self.document_revision)
    }
    pub async fn current(&self, page: &Page) -> Result<bool> {
        Ok(self.same_document(page).await? && self.same_frames()?)
    }
    pub fn generation(&self) -> &str {
        assert!(!self.generation.is_empty());
        self.generation.as_str()
    }
    pub async fn snapshot(
        &mut self,
        page: &Page,
        controls: bool,
        boxes: bool,
        buffer: &mut String,
    ) -> Result<Option<&'static str>> {
        self.references.clear();
        buffer.clear();
        self.nonce = identifier()?;
        // The binding's page shorthand hardcodes `body`. Select only direct
        // document roots to include legacy framesets without matching nested ones.
        // Leave room for the protocol envelope under serde_json's nesting limit.
        const DEPTH: usize = 48;
        let tree = page
            .locator("html > body, html > frameset")
            .aria_snapshot_json(
                AriaSnapshotOptions::default()
                    .mode(AriaSnapshotMode::Ai)
                    .depth(DEPTH as i32)
                    .timeout(
                        page.default_timeout_ms()
                            .min(CAPTURE_LIMIT.as_millis() as f64),
                    )
                    .boxes(boxes),
            )
            .await
            .map_err(snapshot_fault)?;
        let roots = tree.as_array().ok_or(Fault("INVALID_OBSERVATION"))?;
        let mut stack = ArrayVec::<_, { DEPTH + 1 }>::new();
        stack.push(roots.iter());
        let mut cutoff = None;
        let mut visited = 0_u32;
        assert!(buffer.capacity() >= FULL_TEXT_BYTES);
        // Each pass visits a node or pops a previously entered child list.
        for _ in 0..=240_001 {
            let Some(nodes) = stack.last_mut() else {
                return Ok(cutoff);
            };
            let Some(node) = nodes.next() else {
                stack.pop();
                continue;
            };
            visited += 1;
            if visited > 120_000 {
                return Ok(Some("ARIA collection reached the 120,000-node limit."));
            }
            let role = if node.is_string() {
                "text"
            } else {
                node["role"].as_str().ok_or(Fault("INVALID_OBSERVATION"))?
            };
            let depth = stack.len() - 1;
            // Walk child frames even when the iframe has its own fallback text.
            if node["depthLimited"] == true {
                cutoff = Some("ARIA collection reached the nesting limit.");
            }
            if let Some(children) = node["children"].as_array()
                && !children.is_empty()
                && node["redacted"] != true
                && stack.try_push(children.iter()).is_err()
            {
                cutoff = Some("ARIA collection reached the nesting limit.");
            }
            if controls
                && !matches!(
                    role,
                    "textbox"
                        | "searchbox"
                        | "spinbutton"
                        | "combobox"
                        | "button"
                        | "link"
                        | "checkbox"
                        | "radio"
                        | "switch"
                        | "tab"
                        | "slider"
                        | "listbox"
                        | "option"
                        | "menuitem"
                        | "menuitemcheckbox"
                        | "menuitemradio"
                        | "treeitem"
                        | "scrollbar"
                        | "summary"
                        | "iframe"
                )
                && node["cursor"] != "pointer"
                && node.get("expanded").is_none()
                && node.get("value").is_none()
                && node["redacted"] != true
            {
                continue;
            }
            let mut reference = ArrayString::<40>::new();
            let raw = node["ref"].as_str();
            if let Some(raw) = raw {
                if raw.is_empty()
                    || raw.len() > 48
                    || !raw.bytes().all(|b| b.is_ascii_alphanumeric())
                {
                    return Err(Fault("INVALID_OBSERVATION"));
                }
                if self.references.len() == self.references.capacity() {
                    return Ok(Some("ARIA collection reached the 8,192-reference limit."));
                }
                write!(reference, "{}.{}", self.nonce, self.references.len())
                    .expect("bounded reference");
            }
            let start = buffer.len();
            if AriaText(buffer).row(node, role, depth, &reference).is_err() {
                buffer.truncate(start);
                return Ok(Some("ARIA collection reached the 8 MB output limit."));
            }
            if let Some(raw) = raw {
                self.references
                    .push(ArrayString::from(raw).expect("validated reference"));
            }
        }
        unreachable!("bounded ARIA traversal must finish or report a limit")
    }
    pub async fn resolve(&self, page: &Page, id: &str) -> Result<ArrayString<64>> {
        let (generation, index) = id.split_once('.').ok_or(Fault("STALE_REFERENCE"))?;
        if self.document.is_none() || !self.current(page).await? {
            return Err(Fault("STALE_REFERENCE"));
        }
        let mut selector = ArrayString::new();
        if generation == self.generation.as_str() && index.starts_with('d') {
            let number = index[1..]
                .parse::<u16>()
                .ok()
                .filter(|i| *i < 8192)
                .ok_or(Fault("STALE_REFERENCE"))?;
            write!(selector, "observed={generation}.d{number}").expect("bounded element ID");
            if page.locator(selector.as_str()).count().await? != 1 {
                return Err(Fault("STALE_REFERENCE"));
            }
            return Ok(selector);
        }
        if self.nonce.is_empty() || generation != self.nonce.as_str() {
            return Err(Fault("STALE_REFERENCE"));
        }
        let raw = index
            .parse::<usize>()
            .ok()
            .and_then(|i| self.references.get(i))
            .ok_or(Fault("STALE_REFERENCE"))?;
        write!(selector, "aria-ref={raw}").expect("bounded reference");
        Ok(selector)
    }
    pub async fn index(&self, page: &Page, view: &str, params: &Value) -> Result<Value> {
        let mut options = json!({"view":view,"generation":self.generation(),"offset":number(params,"offset",0,0,50_000)?});
        if view == "find" {
            let query = string(params, "query", 512)?.trim();
            if query.is_empty() {
                return Err(Fault("INVALID_REQUEST"));
            }
            options["query"] = json!(query);
        }
        if let Some(id) = params.get("ref") {
            let (generation, suffix) = id
                .as_str()
                .and_then(|s| s.split_once(".d"))
                .ok_or(Fault("STALE_REFERENCE"))?;
            if generation != self.generation() {
                return Err(Fault("STALE_REFERENCE"));
            }
            let index = suffix
                .parse::<u16>()
                .ok()
                .filter(|i| *i < 8192)
                .ok_or(Fault("STALE_REFERENCE"))?;
            options["nodeIndex"] = json!(index);
        }
        let mut result: Value = page
            .evaluate(RENDERED, Some(&options))
            .await
            .map_err(snapshot_fault)?;
        check_size(&result)?;
        if result["stale"] == true {
            return Err(Fault("STALE_REFERENCE"));
        }
        if result["loading"] == true {
            return Err(Fault("DOCUMENT_LOADING"));
        }
        result["observation"] = json!(self.generation());
        Ok(result)
    }
    pub async fn capture(&mut self, page: &Page, params: &Value) -> Result<(Vec<u8>, Value)> {
        self.image = None;
        let revision = self.revision()?;
        let full = flag(params, "fullPage")?;
        // Establish the generation even when a crop or a plain screenshot is
        // the first observation. A later read must not retire its coordinates.
        self.begin(page).await?;
        let metadata = if params["view"] == "visual" {
            Some(self.index(page, "visual", params).await?)
        } else {
            None
        };
        let geometry: Value = page
            .evaluate(GEOMETRY, Some(&self.generation()))
            .await
            .map_err(snapshot_fault)?;
        if let Some(summary) = metadata.as_ref() {
            // Do not pair an image with geometry sampled before a scroll or resize.
            if summary["viewport"][0] != geometry[0]
                || summary["viewport"][1] != geometry[1]
                || summary["scroll"]["position"][0] != geometry[2]
                || summary["scroll"]["position"][1] != geometry[3]
                || summary["regions"] != geometry[11]
            {
                return Err(Fault("STALE_IMAGE"));
            }
        }
        let get = |i: usize| {
            geometry[i]
                .as_f64()
                .filter(|n| n.is_finite())
                .ok_or(Fault("INVALID_OBSERVATION"))
        };
        let view = [get(0)?, get(1)?];
        let mut rect = [0.0, 0.0, view[0], view[1]];
        let mut options = ScreenshotOptions::builder()
            .scale(Scale::Css)
            .caret(Caret::Initial)
            .animations(Animations::Allow)
            .full_page(full)
            .timeout(CAPTURE_LIMIT.as_millis() as f64);
        if full && get(6)? * get(7)? > 40_000_000.0 {
            return Err(Fault("CONTENT_LIMIT"));
        }
        if let Some(clip) = params.get("clip") {
            if full {
                return Err(Fault("INVALID_REQUEST"));
            }
            for (index, key) in ["x", "y", "width", "height"].iter().enumerate() {
                rect[index] = clip[key]
                    .as_f64()
                    .filter(|n| n.is_finite())
                    .ok_or(Fault("INVALID_REQUEST"))?;
            }
            if rect[0] < 0.0
                || rect[1] < 0.0
                || rect[2] <= 0.0
                || rect[3] <= 0.0
                || rect[0] + rect[2] > view[0]
                || rect[1] + rect[3] > view[1]
            {
                return Err(Fault("INVALID_REQUEST"));
            }
            // Stock Playwright clips a non-full-page screenshot to the viewport.
            // Adding the document scroll offset would crop a different point.
            options = options.clip(ScreenshotClip {
                x: rect[0],
                y: rect[1],
                width: rect[2],
                height: rect[3],
            });
        }
        let png = page
            .screenshot(options.build())
            .await
            .map_err(snapshot_fault)?;
        if png.len() < 24 || png.len() > 8 * 1024 * 1024 || !png.starts_with(b"\x89PNG\r\n\x1a\n") {
            return Err(Fault("CONTENT_LIMIT"));
        }
        let width = u32::from_be_bytes(png[16..20].try_into().expect("PNG dimension"));
        let height = u32::from_be_bytes(png[20..24].try_into().expect("PNG dimension"));
        let after: Value = page
            .evaluate(GEOMETRY, Some(&self.generation()))
            .await
            .map_err(snapshot_fault)?;
        if geometry != after || width == 0 || height == 0 || self.revision()? != revision {
            return Err(Fault("STALE_IMAGE"));
        }
        let image = if full {
            None
        } else {
            let id = identifier()?;
            self.image_revision = revision;
            self.image = Some((id, after, rect, width, height));
            Some(id)
        };
        let mut result = json!({
                "format": "png", "mimeType": "image/png",
                "imageId": image.as_ref().map(|v| v.as_str()), "width": width, "height": height,
                "fullPage": full, "coordinateSpace": "image",
                "viewportRect": if full {Value::Null} else {json!({"x": rect[0], "y": rect[1], "width": rect[2], "height": rect[3]})}
        });
        if let Some(metadata) = metadata {
            if !self.current(page).await? {
                self.image = None;
                return Err(Fault("STALE_IMAGE"));
            }
            result["page"] = metadata;
        }
        Ok((png, result))
    }
    pub async fn point(&self, page: &Page, params: &Value) -> Result<(f64, f64)> {
        let (id, geometry, rect, width, height) =
            self.image.as_ref().ok_or(Fault("STALE_IMAGE"))?;
        if params["imageId"].as_str() != Some(id.as_str()) {
            return Err(Fault("STALE_IMAGE"));
        }
        let now: Value = page.evaluate(GEOMETRY, Some(&self.generation())).await?;
        if &now != geometry || self.revision()? != self.image_revision {
            return Err(Fault("STALE_IMAGE"));
        }
        let x = params["x"]
            .as_f64()
            .filter(|x| (0.0..f64::from(*width)).contains(x))
            .ok_or(Fault("INVALID_REQUEST"))?;
        let y = params["y"]
            .as_f64()
            .filter(|y| (0.0..f64::from(*height)).contains(y))
            .ok_or(Fault("INVALID_REQUEST"))?;
        Ok((
            rect[0] + x * rect[2] / f64::from(*width),
            rect[1] + y * rect[3] / f64::from(*height),
        ))
    }
    pub async fn check_image(&self, page: &Page, id: &str) -> Result<()> {
        let Some((stored, geometry, ..)) = &self.image else {
            return Err(Fault("STALE_IMAGE"));
        };
        if stored.as_str() != id {
            return Err(Fault("STALE_IMAGE"));
        }
        let now: Value = page.evaluate(GEOMETRY, Some(&self.generation())).await?;
        if &now != geometry || self.revision()? != self.image_revision {
            return Err(Fault("STALE_IMAGE"));
        }
        Ok(())
    }
}
fn check_size(captured: &Value) -> Result<()> {
    match captured.get("tooLarge").and_then(Value::as_str) {
        None => Ok(()),
        Some("nodes") => Err(Fault("DOCUMENT_NODE_LIMIT")),
        Some("text") => Err(Fault("DOCUMENT_TEXT_LIMIT")),
        Some("markup") => Err(Fault("DOCUMENT_HTML_LIMIT")),
        Some(_) => Err(Fault("INVALID_OBSERVATION")),
    }
}
// A passive read lost its document. This never authorizes retrying input.
pub(crate) fn snapshot_fault(error: playwright_rs::Error) -> Fault {
    match &error {
        playwright_rs::Error::ProtocolError(message)
        | playwright_rs::Error::ServerError(message)
            if message.contains("Execution context was destroyed")
                || message.contains("Cannot find context")
                || message.contains("no execution context")
                || message.contains("Frame was detached")
                || message.contains("Frame has been detached") =>
        {
            Fault("DOCUMENT_LOADING")
        }
        _ => error.into(),
    }
}

const DOCUMENT: &str = "() => [location.href,performance.timeOrigin]";
const RENDERED: &str = include_str!("pages/extract.js");
const GEOMETRY: &str = r#"generation => {
    const state = globalThis[Symbol.for('document-observations')];
    return [innerWidth,innerHeight,scrollX,scrollY,location.href,performance.timeOrigin,
        document.documentElement.scrollWidth,document.documentElement.scrollHeight,
        visualViewport?.scale,visualViewport?.offsetLeft,visualViewport?.offsetTop,
        state?.generation === generation ? state.geometry() : []];
}"#;

pub struct Reading {
    pub text: String,
    pub format: &'static str,
    pub method: &'static str,
    pub fallback_reason: Option<&'static str>,
    pub warning: Option<&'static str>,
}

impl Reading {
    pub fn write(
        self,
        out: &mut Value,
        limit: usize,
        options: &Value,
        artifacts: &mut Artifacts,
    ) -> Result<()> {
        let data = &mut out["data"];
        data["format"] = json!(self.format);
        data["method"] = json!(self.method);
        if let Some(reason) = self.fallback_reason {
            data["fallbackReason"] = json!(reason);
        }
        out["truncation"] = text_result(&self.text, limit, options, artifacts, data)?;
        if let Some(warning) = self.warning {
            out["warnings"]
                .as_array_mut()
                .expect("warnings")
                .push(json!(warning));
        }
        Ok(())
    }
}

pub async fn readable(page: &Page, view: &str, selector: Option<&str>) -> Result<Reading> {
    let options = json!({"view":view});
    let mut captured: Value = if let Some(selector) = selector {
        page.locator(selector)
            .evaluate(RENDERED, Some(options))
            .await
            .map_err(snapshot_fault)?
    } else {
        page.evaluate(RENDERED, Some(&options))
            .await
            .map_err(snapshot_fault)?
    };
    if captured["loading"] == true {
        return Err(Fault("DOCUMENT_LOADING"));
    }
    if captured["stale"] == true {
        return Err(Fault("STALE_REFERENCE"));
    }
    if captured["notHeading"] == true {
        return Err(Fault("NOT_A_HEADING"));
    }
    check_size(&captured)?;
    let Value::String(text) = captured["text"].take() else {
        return Err(Fault("EXTRACTION_FAILED"));
    };
    match captured["kind"].as_str() {
        Some(kind @ ("text" | "markdown")) => {
            return Ok(Reading {
                text,
                format: if kind == "markdown" {
                    "markdown"
                } else {
                    "text"
                },
                method: "document-text",
                fallback_reason: None,
                warning: None,
            });
        }
        Some("structured") => {}
        _ => return Err(Fault("EXTRACTION_FAILED")),
    }
    let Value::String(html) = captured["html"].take() else {
        return Err(Fault("EXTRACTION_FAILED"));
    };
    if html.len() > FULL_TEXT_BYTES {
        return Err(Fault("CONTENT_LIMIT"));
    }
    let frames = captured["frames"].as_u64().unwrap_or(0);
    let heading_only = captured["headingOnly"] == true;
    let parsed = tokio::task::spawn_blocking(move || {
        use html_to_markdown_rs::{CodeBlockStyle, ConversionOptions, HeadingStyle, InlineDataMedia};
        let options = ConversionOptions {
            heading_style: HeadingStyle::Atx,
            code_block_style: CodeBlockStyle::Backticks,
            compact_tables: true,
            wrap: false,
            extract_metadata: false,
            inline_data_media: InlineDataMedia::AltTextOnly,
            max_input_size: Some(FULL_TEXT_BYTES as u64),
            ..Default::default()
        };
        let result = html_to_markdown_rs::convert(&html, options).map_err(|_| "conversion-failed")?;
        let content = result
            .content
            .filter(|value| !value.trim().is_empty())
            .ok_or("empty-markdown")?;
        let warning = if !result.warnings.is_empty() {
            Some("Markdown conversion reported a warning; structure may be incomplete.")
        } else if heading_only {
            Some("Only the heading was found in this section. Check the document or outline for adjacent content.")
        } else if frames > 0 {
            Some("Embedded frame contents are separate. Use a snapshot or viewport image to inspect them.")
        } else {
            None
        };
        Ok(Reading {
            text: content,
            format: "markdown",
            method: "html-to-markdown-rs",
            fallback_reason: None,
            warning,
        })
    })
    .await
    .map_err(|_| Fault("EXTRACTION_FAILED"))?;
    Ok(parsed.unwrap_or_else(|reason| Reading {
        text,
        format: "text",
        method: "browser-filtered-text",
        fallback_reason: Some(reason),
        warning: Some("Extraction used filtered page text; see fallbackReason."),
    }))
}

pub fn text_result(
    text: &str,
    limit: usize,
    p: &Value,
    artifacts: &mut Artifacts,
    data: &mut Value,
) -> Result<Value> {
    if text.len() > FULL_TEXT_BYTES {
        return Err(Fault("CONTENT_LIMIT"));
    }
    let mut chars = text.char_indices();
    let mut end = text.len();
    let mut count = 0usize;
    for (index, _) in &mut chars {
        if count == limit {
            end = index;
        }
        count += 1;
    }
    data["text"] = json!(&text[..end]);
    let truncated = count > limit;
    if flag(p, "saveArtifact")? || (truncated && flag(p, "saveOnTruncation")?) {
        let suffix = if data["format"] == "markdown" {
            "md"
        } else {
            "txt"
        };
        data["artifact"] = artifacts.save(text.as_bytes(), suffix)?;
    }
    Ok(json!({"truncated":truncated,"limit":limit,"characters":count}))
}
