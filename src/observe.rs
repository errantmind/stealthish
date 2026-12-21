//! Bounded observations and their lifetimes. No arbitrary page scripts on the wire.
use crate::data::*;
use arrayvec::ArrayString;
use playwright_rs::{
    Animations, Caret, Page, Scale, ScreenshotClip, ScreenshotOptions,
    protocol::{AriaSnapshotMode, AriaSnapshotOptions},
};
use serde_json::{Value, json};
use std::{
    fmt::Write,
    sync::{Arc, Mutex},
};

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
        let text = page
            .aria_snapshot(
                AriaSnapshotOptions::default()
                    .mode(AriaSnapshotMode::Ai)
                    .boxes(boxes),
            )
            .await
            .map_err(snapshot_fault)?;
        let mut redact = None;
        let mut remaining = FULL_TEXT_BYTES;
        for (index, line) in text.lines().enumerate() {
            if index >= 120_000 {
                return Ok(Some("ARIA collection reached the 120,000-line limit."));
            }
            if line.len() >= remaining {
                return Ok(Some("ARIA collection reached the 8 MB source limit."));
            }
            remaining -= line.len() + 1;
            let leading = line.len() - line.trim_start().len();
            let node = line.trim_start();
            if redact.is_some_and(|indent| leading <= indent) {
                redact = None;
            }
            let role = node
                .strip_prefix("- ")
                .and_then(|s| s.split([' ', ':']).next())
                .unwrap_or("");
            let value_field = matches!(role, "textbox" | "searchbox" | "spinbutton" | "combobox");
            if controls
                && (redact.is_some()
                    || !(value_field
                        || matches!(
                            role,
                            "button"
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
                        )
                        || node.contains("[cursor=pointer]")
                        || node.contains("[expanded")))
            {
                continue;
            }
            let line_start = buffer.len();
            let previous_refs = self.references.len();
            if line_start + line.len() + 20 > FULL_TEXT_BYTES {
                return Ok(Some("ARIA collection reached the 8 MB output limit."));
            }
            if redact.is_some() {
                buffer.push_str(&line[..leading]);
                buffer.push_str("- [value omitted]\n");
                continue;
            }
            if value_field {
                redact = Some(leading);
            }
            // Only unquoted node metadata can contain a real reference. Colons
            // in labels such as "Step 1: Email" must not hide the field's ref.
            let bytes = line.as_bytes();
            let (mut quoted, mut escaped) = (false, false);
            let (mut start, mut end) = (0, line.len());
            let mut hidden = false;
            for (at, byte) in bytes.iter().copied().enumerate() {
                if at < start {
                    continue;
                }
                if quoted {
                    if escaped {
                        escaped = false;
                    } else if byte == b'\\' {
                        escaped = true;
                    } else if byte == b'"' {
                        quoted = false;
                    }
                    continue;
                }
                if byte == b'"' {
                    quoted = true;
                    continue;
                }
                if byte == b':' && bytes.get(at + 1).is_none_or(u8::is_ascii_whitespace) {
                    if value_field {
                        end = at + 1;
                        hidden = true;
                    }
                    break;
                }
                if byte != b'[' || !bytes[at..].starts_with(b"[ref=") {
                    continue;
                }
                let raw_start = at + 5;
                let Some(length) = bytes[raw_start..].iter().take(49).position(|b| *b == b']')
                else {
                    continue;
                };
                let raw = &line[raw_start..raw_start + length];
                if raw.is_empty()
                    || !raw
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
                {
                    continue;
                }
                // Keep only whole lines with resolvable references, including when
                // the document exceeds the reference table before the text budget.
                if self.references.len() == self.references.capacity()
                    || buffer.len() + line.len() - start + 64 > FULL_TEXT_BYTES
                {
                    let reason = if self.references.len() == self.references.capacity() {
                        "ARIA collection reached the 8,192-reference limit."
                    } else {
                        "ARIA collection reached the 8 MB output limit."
                    };
                    buffer.truncate(line_start);
                    self.references.truncate(previous_refs);
                    return Ok(Some(reason));
                }
                self.references
                    .push(ArrayString::from(raw).expect("bounded reference"));
                buffer.push_str(&line[start..at]);
                write!(buffer, "[ref={}.{}]", self.nonce, self.references.len() - 1)
                    .expect("string write");
                start = raw_start + length + 1;
            }
            assert!(buffer.len() + end - start + 20 <= FULL_TEXT_BYTES);
            buffer.push_str(&line[start..end]);
            if hidden {
                buffer.push_str(" [value omitted]");
            }
            buffer.push('\n');
        }
        Ok(None)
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
            .timeout(10000.0);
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
    let structured = match captured["kind"].as_str() {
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
        Some("structured") => true,
        Some("article") => false,
        _ => return Err(Fault("EXTRACTION_FAILED")),
    };
    let Value::String(html) = captured["html"].take() else {
        return Err(Fault("EXTRACTION_FAILED"));
    };
    if html.len() > FULL_TEXT_BYTES {
        return Err(Fault("CONTENT_LIMIT"));
    }
    let frames = captured["frames"].as_u64().unwrap_or(0);
    let heading_only = captured["headingOnly"] == true;
    let parsed = tokio::task::spawn_blocking(move || {
        if structured {
            use html_to_markdown_rs::{
                CodeBlockStyle, ConversionOptions, HeadingStyle, InlineDataMedia,
            };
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
            let result =
                html_to_markdown_rs::convert(&html, options).map_err(|_| "conversion-failed")?;
            let content = result
                .content
                .filter(|value| !value.trim().is_empty())
                .ok_or("empty-markdown")?;
            return Ok(Reading {
                text: content,
                format: "markdown",
                method: "html-to-markdown-rs",
                fallback_reason: None,
                warning: if !result.warnings.is_empty() {
                    Some("Markdown conversion reported a warning; structure may be incomplete.")
                } else if heading_only {
                    Some("Only the heading was found in this section. Check the document or outline for adjacent content.")
                } else if frames > 0 {
                    Some("Embedded frame contents are separate. Use a snapshot or viewport image to inspect them.")
                } else { None },
            });
        }
        let options = trafilatura::Options::default()
            .with_focus(trafilatura::ExtractionFocus::FavorPrecision)
            .with_exclude_comments(true)
            .with_html_date_mode(trafilatura::HtmlDateMode::Disabled);
        let article = trafilatura::extract(&html, &options).map_err(|_| "parser-failed")?;
        if article.content_text.trim().is_empty() {
            return Err("no-article");
        }
        Ok(Reading {
            text: article.content_text,
            format: "text",
            method: "trafilatura-rust",
            fallback_reason: None,
            warning: None,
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
