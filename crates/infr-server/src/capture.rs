//! Records mirrored OTLP requests for offline loading. The receiver needs no database.
//!
//! A capture is segment files of frames. A frame says what the request was (its path, its
//! encoding, its sender and tenant, when it came) and holds its body as received, then a
//! checksum of both. Each frame is written and synced before the request is answered. A frame
//! cut short by a crash, or one whose checksum fails, ends the segment it is in.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use serde::{Deserialize, Serialize};

use crate::otlp::{self, Signal};

pub const VERSION: u32 = 1;
/// A segment is closed and the next begun past this size.
const SEGMENT_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Frame {
    pub v: u32,
    pub path: String,
    /// `Content-Encoding` as sent: empty, or `gzip`.
    pub encoding: String,
    pub sender: String,
    pub tenant: String,
    pub received_ns: u64,
    #[serde(skip)]
    pub body: Vec<u8>,
}

fn checksum(header: &[u8], body: &[u8]) -> u64 {
    let mut h = xxhash_rust::xxh3::Xxh3::new();
    h.update(header);
    h.update(body);
    h.digest()
}

/// A frame as bytes: header length, header, body length, body, checksum of header and body.
pub fn encode(frame: &Frame) -> Vec<u8> {
    let header = serde_json::to_vec(frame).unwrap_or_default();
    let mut out = Vec::with_capacity(header.len() + frame.body.len() + 20);
    out.extend_from_slice(&(header.len() as u32).to_le_bytes());
    out.extend_from_slice(&header);
    out.extend_from_slice(&(frame.body.len() as u64).to_le_bytes());
    out.extend_from_slice(&frame.body);
    out.extend_from_slice(&checksum(&header, &frame.body).to_le_bytes());
    out
}

/// The whole frames of a segment, in order, and whether its end was cut short.
pub fn decode_segment(bytes: &[u8]) -> (Vec<Frame>, bool) {
    let mut frames = Vec::new();
    let mut at = 0usize;
    let take = |at: &mut usize, n: usize| -> Option<&[u8]> {
        let end = at.checked_add(n).filter(|end| *end <= bytes.len())?;
        let slice = &bytes[*at..end];
        *at = end;
        Some(slice)
    };
    while at < bytes.len() {
        let whole = (|| {
            let hlen = u32::from_le_bytes(take(&mut at, 4)?.try_into().ok()?) as usize;
            let header = take(&mut at, hlen)?;
            let blen = u64::from_le_bytes(take(&mut at, 8)?.try_into().ok()?) as usize;
            let body = take(&mut at, blen)?;
            let sum = u64::from_le_bytes(take(&mut at, 8)?.try_into().ok()?);
            if sum != checksum(header, body) {
                return None;
            }
            let mut frame: Frame = serde_json::from_slice(header).ok()?;
            frame.body = body.to_vec();
            Some(frame)
        })();
        match whole {
            Some(frame) => frames.push(frame),
            None => return (frames, true),
        }
    }
    (frames, false)
}

/// A capture's segment files, in name order: the order they were written in.
pub fn segments(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut names: Vec<PathBuf> = std::fs::read_dir(dir)?.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.extension().is_some_and(|x| x == "cap")).collect();
    names.sort();
    Ok(names)
}

/// One segment's whole frames, and whether its end was cut short.
pub fn read_segment(path: &Path) -> std::io::Result<(Vec<Frame>, bool)> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)?.read_to_end(&mut bytes)?;
    Ok(decode_segment(&bytes))
}

/// Every frame of a capture, segment by segment in name order, and how many segments ended cut
/// short. All of it in memory: a load reads one segment at a time instead.
pub fn read_capture(dir: &Path) -> std::io::Result<(Vec<Frame>, usize)> {
    let (mut frames, mut torn) = (Vec::new(), 0);
    for name in segments(dir)? {
        let (more, cut) = read_segment(&name)?;
        frames.extend(more);
        torn += usize::from(cut);
    }
    Ok((frames, torn))
}

/// Where a capture writes, and its bounds.
pub struct Writer {
    dir: PathBuf,
    file: Option<(std::fs::File, u64)>,
    written: u64,
    pub max_bytes: u64,
    pub min_free_bytes: u64,
    next: u64,
    /// For tests: the next write stops after this many bytes and fails, as on a disk that fills.
    fail_after: Option<usize>,
}

impl Writer {
    /// A writer into `dir`. What the directory holds already counts against `max_bytes`: a
    /// capture started again does not get its allowance again.
    pub fn new(dir: &Path, max_bytes: u64, min_free_bytes: u64) -> std::io::Result<Writer> {
        std::fs::create_dir_all(dir)?;
        let mut written = 0;
        for name in segments(dir)? {
            written += std::fs::metadata(&name)?.len();
        }
        Ok(Writer { dir: dir.to_path_buf(), file: None, written, max_bytes, min_free_bytes, next: 0, fail_after: None })
    }

    /// For tests: the next write stops after `bytes` and fails.
    pub fn fail_next_write_after(&mut self, bytes: usize) {
        self.fail_after = Some(bytes);
    }

    /// Writes a frame and syncs it. Refuses past the capture's bounds.
    pub fn write(&mut self, frame: &Frame) -> Result<(), String> {
        let bytes = encode(frame);
        if self.written + bytes.len() as u64 > self.max_bytes {
            return Err(format!("the capture holds {} bytes, its limit", self.written));
        }
        if free_bytes(&self.dir).is_some_and(|free| free < self.min_free_bytes + bytes.len() as u64) {
            return Err("the disk is near full: the capture stops before the host's own work is hurt".into());
        }
        if self.file.as_ref().is_none_or(|(_, size)| *size >= SEGMENT_BYTES) {
            use std::os::unix::fs::OpenOptionsExt;
            let name = self.dir.join(format!("{:020}-{:06}.cap", crate::otlp_http::now_ns(), self.next));
            self.next += 1;
            let file = std::fs::OpenOptions::new().create_new(true).append(true).mode(0o600).open(&name).map_err(|e| format!("{}: {e}", name.display()))?;
            self.file = Some((file, 0));
        }
        let (file, size) = self.file.as_mut().expect("opened above");
        let wrote = match self.fail_after.take() {
            Some(n) => file.write_all(&bytes[..n.min(bytes.len())]).and_then(|()| Err(std::io::Error::other("told to fail part way"))),
            None => file.write_all(&bytes).and_then(|()| file.sync_data()),
        };
        if let Err(e) = wrote {
            // The frame is cut off back to the last whole one, and the segment closed: frames after
            // a damaged one in the same segment would never be loaded, though each got its 200.
            let _ = file.set_len(*size).and_then(|()| file.sync_data());
            self.file = None;
            return Err(format!("writing the capture: {e}"));
        }
        *size += bytes.len() as u64;
        self.written += bytes.len() as u64;
        Ok(())
    }
}

fn free_bytes(dir: &Path) -> Option<u64> {
    let out = std::process::Command::new("df").arg("--output=avail").arg("-B1").arg(dir).output().ok()?;
    String::from_utf8_lossy(&out.stdout).lines().nth(1)?.trim().parse().ok()
}

/// Equal, compared in a time that does not depend on where they differ.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

struct Capture {
    /// For the lab's rehearsal of a slow mirror: every answer waits this long.
    delay: std::time::Duration,
    token: String,
    sender: String,
    tenant: String,
    writer: tokio::sync::Mutex<Writer>,
}

/// The capture's listener: the same paths as the server's, a token from a file, no database.
pub fn router(writer: Writer, token: String, sender: String, tenant: String, delay: std::time::Duration) -> Router {
    let capture = Arc::new(Capture { delay, token, sender, tenant, writer: tokio::sync::Mutex::new(writer) });
    Router::new()
        .route("/v1/metrics", post(handle))
        .route("/v1/logs", post(handle))
        .route("/v1/traces", post(handle))
        .layer(DefaultBodyLimit::max(otlp::MAX_BODY_BYTES as usize))
        .with_state(capture)
}

async fn handle(State(capture): State<Arc<Capture>>, uri: Uri, headers: HeaderMap, body: Bytes) -> Response {
    let Some(signal) = Signal::from_path(uri.path()) else { return (StatusCode::NOT_FOUND, "not an OTLP path").into_response() };
    tokio::time::sleep(capture.delay).await;
    let given = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer "));
    if !given.is_some_and(|g| same(g.as_bytes(), capture.token.as_bytes())) {
        return (StatusCode::UNAUTHORIZED, "send the capture's token in a header `Authorization: Bearer TOKEN`").into_response();
    }
    if let Err(refusal) = crate::otlp_http::body(&headers, &[]) {
        // Only the type is checked here: the body is kept as it came, and decoded when it is loaded.
        if refusal.status() == StatusCode::UNSUPPORTED_MEDIA_TYPE {
            return refusal;
        }
    }
    let encoding = headers.get(header::CONTENT_ENCODING).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    let frame = Frame { v: VERSION, path: signal.path().into(), encoding, sender: capture.sender.clone(), tenant: capture.tenant.clone(), received_ns: crate::otlp_http::now_ns(), body: body.to_vec() };
    match capture.writer.lock().await.write(&frame) {
        Ok(()) => crate::otlp_http::answer(signal, &crate::otlp_http::Ingested { rejected: 0, why: String::new() }),
        Err(why) => (StatusCode::SERVICE_UNAVAILABLE, [(header::RETRY_AFTER, "60")], why).into_response(),
    }
}
