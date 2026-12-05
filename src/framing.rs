//! UTF-8 request framing for the foreground CLI. JSON validation follows framing.

use std::io::{self, BufRead, BufReader, Read};

/// The dev17 request limit excludes the line ending.
pub const REQUEST_BYTES_MAX: usize = 1024 * 1024;
const PIPE_BUFFER_BYTES: usize = 16 * 1024;
const _: () = assert!(PIPE_BUFFER_BYTES != 0 && PIPE_BUFFER_BYTES < REQUEST_BYTES_MAX);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameError {
    Read(io::ErrorKind),
    TooLarge,
    InvalidUtf8,
}

/// One allocation for the pipe buffer and one for the longest permitted frame.
/// The returned text borrows the frame until the caller reads the next request.
pub struct RequestReader<R> {
    source: BufReader<R>,
    frame: Box<[u8]>,
    closed: bool,
}

impl<R: Read> RequestReader<R> {
    pub fn new(source: R) -> Self {
        Self {
            source: BufReader::with_capacity(PIPE_BUFFER_BYTES, source),
            // A maximum-length request can have a CR before its LF.
            frame: vec![0; REQUEST_BYTES_MAX + 1].into_boxed_slice(),
            closed: false,
        }
    }

    /// Accept LF, CRLF, and a complete final line at EOF. A framing error is
    /// terminal: never reinterpret the tail of a failed request as a new one.
    pub fn read_request(&mut self) -> Result<Option<&str>, FrameError> {
        if self.closed {
            return Ok(None);
        }
        self.closed = true;
        let mut used = 0;
        // Each nonterminal read contributes at least one byte. Allow one last
        // read for the delimiter or EOF after filling the entire frame.
        for _ in 0..=self.frame.len() {
            let data = self
                .source
                .fill_buf()
                .map_err(|e| FrameError::Read(e.kind()))?;
            let eof = data.is_empty();
            assert!(used <= self.frame.len());
            let remaining = self.frame.len() - used;
            let inspect = &data[..data.len().min(remaining + 1)];
            let newline = inspect.iter().position(|byte| *byte == b'\n');
            let count = newline.unwrap_or(inspect.len());
            if count > remaining {
                return Err(FrameError::TooLarge);
            }
            self.frame[used..used + count].copy_from_slice(&inspect[..count]);
            self.source.consume(count + usize::from(newline.is_some()));
            used += count;
            if !eof && newline.is_none() {
                assert!(count != 0);
                // Only CR may occupy the extra byte. Do not wait on a peer
                // for a delimiter once it has already exceeded the limit.
                if used > REQUEST_BYTES_MAX && self.frame[REQUEST_BYTES_MAX] != b'\r' {
                    return Err(FrameError::TooLarge);
                }
                continue;
            }
            if eof && used == 0 {
                return Ok(None);
            }
            let raw = &self.frame[..used];
            let body = raw.strip_suffix(b"\r").unwrap_or(raw);
            if body.len() > REQUEST_BYTES_MAX {
                return Err(FrameError::TooLarge);
            }
            let text = str::from_utf8(body).map_err(|_| FrameError::InvalidUtf8)?;
            self.closed = eof;
            return Ok(Some(text));
        }
        unreachable!("a progressing request exhausted the framing bound");
    }
}
