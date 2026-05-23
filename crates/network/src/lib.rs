//! Network inspector model for atomio.
//!
//! Decodes CDP `Network` domain events into a typed [`NetworkRequest`]
//! lifecycle. Pure model -- no I/O, no async. The bridge layer feeds raw
//! event payloads in via `NetworkRegistry::on_*` handlers; the UI reads
//! [`NetworkRegistry::iter`] for rendering and [`NetworkRegistry::get`]
//! for the request detail view.
//!
//! ### CDP events handled
//!
//! - `Network.requestWillBeSent` -- creates entry in `Pending` state
//! - `Network.responseReceived` -- transitions to `Headers`
//! - `Network.loadingFinished` -- transitions to `Done`
//! - `Network.loadingFailed` -- transitions to `Failed`
//! - WebSocket frames (sent/received) collected separately on the entry
//!
//! Hermes / Metro emit a subset of these. We tolerate missing fields.

use serde_json::Value;
use std::collections::HashMap;

/// HTTP method, parsed from the request payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Method {
    Get,
    Post,
    Put,
    Patch,
    Delete,
    Head,
    Options,
    Other,
}

impl Method {
    pub fn parse(s: &str) -> Self {
        match s.to_ascii_uppercase().as_str() {
            "GET" => Method::Get,
            "POST" => Method::Post,
            "PUT" => Method::Put,
            "PATCH" => Method::Patch,
            "DELETE" => Method::Delete,
            "HEAD" => Method::Head,
            "OPTIONS" => Method::Options,
            _ => Method::Other,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Method::Get => "GET",
            Method::Post => "POST",
            Method::Put => "PUT",
            Method::Patch => "PATCH",
            Method::Delete => "DEL",
            Method::Head => "HEAD",
            Method::Options => "OPT",
            Method::Other => "???",
        }
    }

    /// Full upper-case method name. Distinct from [`Method::label`], which
    /// abbreviates `DELETE` -> `DEL` and `OPTIONS` -> `OPT` so the column
    /// stays narrow. Used for filter matching.
    pub fn canonical(self) -> &'static str {
        match self {
            Method::Get => "GET",
            Method::Post => "POST",
            Method::Put => "PUT",
            Method::Patch => "PATCH",
            Method::Delete => "DELETE",
            Method::Head => "HEAD",
            Method::Options => "OPTIONS",
            Method::Other => "",
        }
    }
}

/// Resource type bucket from CDP `Network.requestWillBeSent.type`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResourceKind {
    Xhr,
    Fetch,
    Document,
    Stylesheet,
    Script,
    Image,
    Font,
    WebSocket,
    EventSource,
    Other,
}

impl ResourceKind {
    pub fn from_cdp(s: &str) -> Self {
        match s {
            "XHR" => Self::Xhr,
            "Fetch" => Self::Fetch,
            "Document" => Self::Document,
            "Stylesheet" => Self::Stylesheet,
            "Script" => Self::Script,
            "Image" => Self::Image,
            "Font" => Self::Font,
            "WebSocket" => Self::WebSocket,
            "EventSource" => Self::EventSource,
            _ => Self::Other,
        }
    }
}

/// Lifecycle state.
#[derive(Debug, Clone, PartialEq)]
pub enum RequestState {
    /// `requestWillBeSent` seen; no response yet.
    Pending,
    /// `responseReceived` seen; downloading or done.
    Headers { status: u16, mime: String },
    /// `loadingFinished` seen.
    Done {
        status: u16,
        mime: String,
        encoded_bytes: u64,
        duration_ms: f64,
    },
    /// `loadingFailed` seen.
    Failed { reason: String },
}

/// Source location for a request initiator. Populated from the top
/// stack frame of CDP `Network.requestWillBeSent.initiator.stack`
/// when the runtime captured one (asynchronous boundaries can erase
/// the stack entirely, in which case [`NetworkRequest::initiator`]
/// is `None`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InitiatorLocation {
    pub url: String,
    /// Zero-based line number.
    pub line: u32,
    /// Zero-based column number.
    pub column: u32,
    /// Optional JS function name reported by the runtime. Empty
    /// string when the engine left it blank.
    pub function_name: String,
}

/// One captured request with its lifecycle state and metadata.
#[derive(Debug, Clone)]
pub struct NetworkRequest {
    /// CDP `requestId`.
    pub id: String,
    pub method: Method,
    pub url: String,
    pub kind: ResourceKind,
    pub state: RequestState,
    /// CDP timestamp (seconds, monotonic) when request was sent.
    pub start_ts: f64,
    /// Request headers seen so far.
    pub req_headers: Vec<(String, String)>,
    /// Response headers, populated on `responseReceived`.
    pub resp_headers: Vec<(String, String)>,
    /// Optional WebSocket frames captured for upgraded requests.
    pub ws_frames: Vec<WsFrame>,
    /// Where in user code this request was triggered from, when CDP
    /// captured a stack. `None` for boundary requests (initial page
    /// load, async work past a stack-clearing yield, etc).
    pub initiator: Option<InitiatorLocation>,
    /// Response body, fetched lazily via `Network.getResponseBody` when
    /// the user selects the request. `None` until fetched (or if the
    /// fetch failed / the body was evicted by the runtime).
    pub body: Option<ResponseBody>,
}

/// A fetched response body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResponseBody {
    /// The body as returned by CDP. For text responses this is the
    /// content; for binary responses (`base64_encoded == true`) it's
    /// the base64 blob, which the UI summarises rather than dumps.
    pub data: String,
    /// Whether `data` is base64-encoded binary rather than text.
    pub base64_encoded: bool,
}

impl ResponseBody {
    /// A single-line, display-ready preview of the body.
    ///
    /// - Binary bodies report their decoded size: `(binary, 4.0 KB)`.
    /// - JSON text is compacted onto one line (whitespace runs
    ///   collapsed) so a pretty-printed payload doesn't blow out the
    ///   detail strip.
    /// - Other text is passed through with whitespace flattened.
    ///
    /// `max_len` caps the returned length, appending `...` when the
    /// preview is truncated.
    pub fn preview(&self, max_len: usize) -> String {
        if self.base64_encoded {
            // base64 expands by 4/3; recover the approximate byte size.
            let approx_bytes = self.data.len() * 3 / 4;
            return format!("(binary, {})", format_bytes(approx_bytes as u64));
        }
        let flattened: String = {
            let mut out = String::with_capacity(self.data.len());
            let mut last_was_space = false;
            for c in self.data.chars() {
                if c.is_whitespace() {
                    if !last_was_space {
                        out.push(' ');
                        last_was_space = true;
                    }
                } else {
                    out.push(c);
                    last_was_space = false;
                }
            }
            out.trim().to_string()
        };
        if flattened.chars().count() > max_len {
            let head: String = flattened.chars().take(max_len).collect();
            format!("{head}...")
        } else {
            flattened
        }
    }
}

/// One WebSocket frame (sent or received).
#[derive(Debug, Clone)]
pub struct WsFrame {
    pub direction: WsDirection,
    pub opcode: u8,
    pub payload: String,
    pub ts: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WsDirection {
    Sent,
    Received,
}

/// In-memory registry of captured requests, ordered by arrival.
#[derive(Debug, Default, Clone)]
pub struct NetworkRegistry {
    by_id: HashMap<String, usize>,
    items: Vec<NetworkRequest>,
    capacity: usize,
}

impl NetworkRegistry {
    pub fn new() -> Self {
        Self::with_capacity(2000)
    }

    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            by_id: HashMap::new(),
            items: Vec::new(),
            capacity: capacity.max(1),
        }
    }

    /// Apply a `Network.requestWillBeSent` payload.
    pub fn on_request_will_be_sent(&mut self, params: &Value) -> Option<&NetworkRequest> {
        let id = params.get("requestId")?.as_str()?.to_string();
        let req = params.get("request")?;
        let url = req.get("url")?.as_str()?.to_string();
        let method = Method::parse(req.get("method")?.as_str()?);
        let kind = params
            .get("type")
            .and_then(|v| v.as_str())
            .map(ResourceKind::from_cdp)
            .unwrap_or(ResourceKind::Other);
        let start_ts = params
            .get("timestamp")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0);
        let req_headers = parse_headers(req.get("headers"));
        let initiator = parse_initiator(params.get("initiator"));

        let entry = NetworkRequest {
            id: id.clone(),
            method,
            url,
            kind,
            state: RequestState::Pending,
            start_ts,
            req_headers,
            resp_headers: Vec::new(),
            ws_frames: Vec::new(),
            initiator,
            body: None,
        };
        self.insert(entry);
        self.get(&id)
    }

    /// Apply a `Network.responseReceived` payload.
    pub fn on_response_received(&mut self, params: &Value) -> Option<&NetworkRequest> {
        let id = params.get("requestId")?.as_str()?;
        let resp = params.get("response")?;
        let status = resp.get("status").and_then(|v| v.as_u64()).unwrap_or(0) as u16;
        let mime = resp
            .get("mimeType")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let resp_headers = parse_headers(resp.get("headers"));
        let item = self.get_mut(id)?;
        item.resp_headers = resp_headers;
        item.state = RequestState::Headers {
            status,
            mime: mime.clone(),
        };
        // also update kind if responseReceived knows better
        if let Some(t) = params.get("type").and_then(|v| v.as_str()) {
            item.kind = ResourceKind::from_cdp(t);
        }
        self.get(id)
    }

    /// Apply a `Network.loadingFinished` payload.
    pub fn on_loading_finished(&mut self, params: &Value) -> Option<&NetworkRequest> {
        let id = params.get("requestId")?.as_str()?;
        let end_ts = params
            .get("timestamp")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0);
        let encoded = params
            .get("encodedDataLength")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0) as u64;
        let item = self.get_mut(id)?;
        let (status, mime) = match &item.state {
            RequestState::Headers { status, mime } => (*status, mime.clone()),
            _ => (0, String::new()),
        };
        let duration_ms = ((end_ts - item.start_ts) * 1000.0).max(0.0);
        item.state = RequestState::Done {
            status,
            mime,
            encoded_bytes: encoded,
            duration_ms,
        };
        self.get(id)
    }

    /// Apply a `Network.loadingFailed` payload.
    pub fn on_loading_failed(&mut self, params: &Value) -> Option<&NetworkRequest> {
        let id = params.get("requestId")?.as_str()?;
        let reason = params
            .get("errorText")
            .and_then(|v| v.as_str())
            .unwrap_or("loading failed")
            .to_string();
        let item = self.get_mut(id)?;
        item.state = RequestState::Failed { reason };
        self.get(id)
    }

    /// Store a fetched response body against a request. No-op if the
    /// request id is unknown (it may have been evicted between the
    /// fetch request and its response). Returns the updated request.
    pub fn set_response_body(
        &mut self,
        id: &str,
        data: impl Into<String>,
        base64_encoded: bool,
    ) -> Option<&NetworkRequest> {
        let item = self.get_mut(id)?;
        item.body = Some(ResponseBody {
            data: data.into(),
            base64_encoded,
        });
        self.get(id)
    }

    /// Apply a `Network.webSocketFrameSent` / `webSocketFrameReceived`.
    pub fn on_ws_frame(
        &mut self,
        direction: WsDirection,
        params: &Value,
    ) -> Option<&NetworkRequest> {
        let id = params.get("requestId")?.as_str()?;
        let ts = params
            .get("timestamp")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0);
        let frame = params.get("response")?;
        let opcode = frame.get("opcode").and_then(|v| v.as_u64()).unwrap_or(0) as u8;
        let payload = frame
            .get("payloadData")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let item = self.get_mut(id)?;
        item.ws_frames.push(WsFrame {
            direction,
            opcode,
            payload,
            ts,
        });
        self.get(id)
    }

    /// Drop everything. Used on disconnect.
    pub fn clear(&mut self) {
        self.by_id.clear();
        self.items.clear();
    }

    /// Iterate over all captured requests in arrival order.
    pub fn iter(&self) -> impl Iterator<Item = &NetworkRequest> {
        self.items.iter()
    }

    /// Iterate over captured requests whose URL or method matches `query`
    /// (case-insensitive substring). An empty / whitespace-only query
    /// returns every request, so callers can pass the raw filter string
    /// without conditional branching.
    pub fn iter_filtered<'a>(
        &'a self,
        query: &'a str,
    ) -> impl Iterator<Item = &'a NetworkRequest> + 'a {
        let trimmed = query.trim();
        let needle = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_lowercase())
        };
        self.items.iter().filter(move |req| match &needle {
            None => true,
            Some(n) => {
                req.url.to_lowercase().contains(n)
                    || req.method.canonical().to_lowercase().contains(n)
            }
        })
    }

    /// Number of requests matching `query`. Cheaper to call than collecting
    /// from [`Self::iter_filtered`] when only the count is needed (header
    /// chip).
    pub fn count_filtered(&self, query: &str) -> usize {
        self.iter_filtered(query).count()
    }

    /// Iterate over requests that pass both the URL/method substring
    /// query AND the `api_only` toggle. `api_only=false` is the same as
    /// [`Self::iter_filtered`]; `api_only=true` further restricts to
    /// requests where [`NetworkRequest::is_api_call`] holds. Used by the
    /// pane when the user enables the "API only" mode -- hides the
    /// bundle / asset traffic that's noise during API debugging.
    pub fn iter_filtered_kinds<'a>(
        &'a self,
        query: &'a str,
        api_only: bool,
    ) -> impl Iterator<Item = &'a NetworkRequest> + 'a {
        self.iter_filtered(query)
            .filter(move |r| !api_only || r.is_api_call())
    }

    /// Match-count for the combined text + kind filter.
    pub fn count_filtered_kinds(&self, query: &str, api_only: bool) -> usize {
        self.iter_filtered_kinds(query, api_only).count()
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn get(&self, id: &str) -> Option<&NetworkRequest> {
        self.by_id.get(id).and_then(|i| self.items.get(*i))
    }

    fn get_mut(&mut self, id: &str) -> Option<&mut NetworkRequest> {
        let i = *self.by_id.get(id)?;
        self.items.get_mut(i)
    }

    /// Insert or replace by id. Maintains capacity by FIFO eviction.
    fn insert(&mut self, entry: NetworkRequest) {
        if let Some(&i) = self.by_id.get(&entry.id) {
            self.items[i] = entry;
            return;
        }
        if self.items.len() >= self.capacity {
            // Evict oldest.
            let evicted = self.items.remove(0);
            self.by_id.remove(&evicted.id);
            // Reindex remaining.
            for (i, item) in self.items.iter().enumerate() {
                self.by_id.insert(item.id.clone(), i);
            }
        }
        let idx = self.items.len();
        self.by_id.insert(entry.id.clone(), idx);
        self.items.push(entry);
    }
}

fn parse_headers(value: Option<&Value>) -> Vec<(String, String)> {
    let Some(obj) = value.and_then(|v| v.as_object()) else {
        return Vec::new();
    };
    obj.iter()
        .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
        .collect()
}

/// Extract the topmost stack frame from a CDP `initiator` payload.
///
/// CDP shapes the field as:
/// `{ "type": "script", "stack": { "callFrames": [{...}, ...] }, ... }`
///
/// The initiator can also be `"parser"` (HTML parser triggered, no
/// stack), `"preflight"`, or `"other"` -- these all return `None`. A
/// `script` initiator without any captured frames also yields `None`;
/// the runtime drops the stack on async boundaries and we honour that
/// by reporting no location rather than pointing at the wrong line.
fn parse_initiator(value: Option<&Value>) -> Option<InitiatorLocation> {
    let initiator = value?;
    let frame = initiator
        .get("stack")?
        .get("callFrames")?
        .as_array()?
        .first()?;
    let url = frame.get("url").and_then(|v| v.as_str())?.to_string();
    if url.is_empty() {
        // CDP sometimes emits a frame with everything blank when the
        // engine knows there's *a* frame but couldn't symbolicate it.
        // Pretend it wasn't there -- the chip would be useless.
        return None;
    }
    let line = frame.get("lineNumber").and_then(|v| v.as_u64())? as u32;
    let column = frame
        .get("columnNumber")
        .and_then(|v| v.as_u64())
        .unwrap_or(0) as u32;
    let function_name = frame
        .get("functionName")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    Some(InitiatorLocation {
        url,
        line,
        column,
        function_name,
    })
}

/// Format a byte count for display in the request list. Uses 1024-based
/// units to match Chrome DevTools. Values under 1 KB render as `"N B"`;
/// larger values use one decimal: `"1.5 KB"`, `"3.2 MB"`, `"1.0 GB"`.
pub fn format_bytes(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = KB * 1024;
    const GB: u64 = MB * 1024;
    if bytes < KB {
        return format!("{bytes} B");
    }
    let (n, unit) = if bytes < MB {
        (bytes as f64 / KB as f64, "KB")
    } else if bytes < GB {
        (bytes as f64 / MB as f64, "MB")
    } else {
        (bytes as f64 / GB as f64, "GB")
    };
    format!("{n:.1} {unit}")
}

impl NetworkRequest {
    /// Bytes received once the response finished loading. `None` while the
    /// request is still pending or has only headers; `Some(0)` for failed
    /// requests so the UI can render `"0 B"` rather than `"-"`.
    pub fn encoded_bytes(&self) -> Option<u64> {
        match &self.state {
            RequestState::Done { encoded_bytes, .. } => Some(*encoded_bytes),
            RequestState::Failed { .. } => Some(0),
            _ => None,
        }
    }

    /// Display string for the size column. `"-"` while pending, otherwise
    /// the byte count formatted via [`format_bytes`].
    pub fn size_label(&self) -> String {
        match self.encoded_bytes() {
            Some(b) => format_bytes(b),
            None => "-".to_string(),
        }
    }

    /// True for requests the user typically wants to inspect while
    /// debugging an application: `fetch` / `XMLHttpRequest` /
    /// `WebSocket` / `EventSource`. False for bundle, image, font,
    /// stylesheet, etc. -- the asset traffic that's noise when you're
    /// chasing an API call.
    pub fn is_api_call(&self) -> bool {
        matches!(
            self.kind,
            ResourceKind::Xhr
                | ResourceKind::Fetch
                | ResourceKind::WebSocket
                | ResourceKind::EventSource
        )
    }
}

impl NetworkRegistry {
    /// Total bytes received across all completed requests. Pending /
    /// headers-only / failed requests contribute nothing. Useful for the
    /// pane header to show cumulative download size at a glance.
    pub fn total_bytes(&self) -> u64 {
        self.items
            .iter()
            .filter_map(|r| match &r.state {
                RequestState::Done { encoded_bytes, .. } => Some(*encoded_bytes),
                _ => None,
            })
            .sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn method_parsing() {
        assert_eq!(Method::parse("get"), Method::Get);
        assert_eq!(Method::parse("POST"), Method::Post);
        assert_eq!(Method::parse("WAT"), Method::Other);
    }

    #[test]
    fn lifecycle_pending_to_done() {
        let mut reg = NetworkRegistry::new();
        let will = serde_json::json!({
            "requestId": "1",
            "request": {"url": "https://api/x", "method": "GET", "headers": {"Accept": "*/*"}},
            "type": "Fetch",
            "timestamp": 100.0,
        });
        reg.on_request_will_be_sent(&will).unwrap();
        let resp = serde_json::json!({
            "requestId": "1",
            "response": {"status": 200, "mimeType": "application/json", "headers": {"X": "y"}},
            "type": "Fetch",
        });
        reg.on_response_received(&resp).unwrap();
        let fin = serde_json::json!({
            "requestId": "1",
            "encodedDataLength": 123,
            "timestamp": 100.5,
        });
        let item = reg.on_loading_finished(&fin).unwrap();
        match &item.state {
            RequestState::Done {
                status,
                encoded_bytes,
                duration_ms,
                ..
            } => {
                assert_eq!(*status, 200);
                assert_eq!(*encoded_bytes, 123);
                assert!((duration_ms - 500.0).abs() < 1.0);
            }
            other => panic!("expected Done, got {:?}", other),
        }
        assert_eq!(item.method, Method::Get);
        assert_eq!(item.kind, ResourceKind::Fetch);
        assert_eq!(item.req_headers.len(), 1);
        assert_eq!(item.resp_headers.len(), 1);
    }

    #[test]
    fn loading_failed_transitions() {
        let mut reg = NetworkRegistry::new();
        reg.on_request_will_be_sent(&serde_json::json!({
            "requestId": "x",
            "request": {"url": "u", "method": "GET"},
            "timestamp": 1.0,
        }))
        .unwrap();
        reg.on_loading_failed(&serde_json::json!({
            "requestId": "x",
            "errorText": "DNS",
        }))
        .unwrap();
        match &reg.get("x").unwrap().state {
            RequestState::Failed { reason } => assert_eq!(reason, "DNS"),
            _ => panic!("expected Failed"),
        }
    }

    #[test]
    fn ws_frames_collected() {
        let mut reg = NetworkRegistry::new();
        reg.on_request_will_be_sent(&serde_json::json!({
            "requestId": "ws",
            "request": {"url": "ws://x", "method": "GET"},
            "type": "WebSocket",
            "timestamp": 0.0,
        }))
        .unwrap();
        reg.on_ws_frame(
            WsDirection::Sent,
            &serde_json::json!({
                "requestId": "ws",
                "timestamp": 1.0,
                "response": {"opcode": 1, "payloadData": "ping"},
            }),
        )
        .unwrap();
        reg.on_ws_frame(
            WsDirection::Received,
            &serde_json::json!({
                "requestId": "ws",
                "timestamp": 1.1,
                "response": {"opcode": 1, "payloadData": "pong"},
            }),
        )
        .unwrap();
        let item = reg.get("ws").unwrap();
        assert_eq!(item.ws_frames.len(), 2);
        assert_eq!(item.ws_frames[0].direction, WsDirection::Sent);
        assert_eq!(item.ws_frames[1].payload, "pong");
    }

    #[test]
    fn capacity_evicts_oldest() {
        let mut reg = NetworkRegistry::with_capacity(2);
        for i in 0..3 {
            reg.on_request_will_be_sent(&serde_json::json!({
                "requestId": format!("{i}"),
                "request": {"url": "u", "method": "GET"},
                "timestamp": 0.0,
            }))
            .unwrap();
        }
        assert_eq!(reg.len(), 2);
        assert!(reg.get("0").is_none());
        assert!(reg.get("1").is_some());
        assert!(reg.get("2").is_some());
    }

    #[test]
    fn missing_required_fields_returns_none() {
        let mut reg = NetworkRegistry::new();
        let v = serde_json::json!({"request": {}});
        assert!(reg.on_request_will_be_sent(&v).is_none());
    }

    #[test]
    fn clear_drops_everything() {
        let mut reg = NetworkRegistry::new();
        reg.on_request_will_be_sent(&serde_json::json!({
            "requestId": "1",
            "request": {"url": "u", "method": "GET"},
            "timestamp": 0.0,
        }));
        reg.clear();
        assert!(reg.is_empty());
    }

    #[test]
    fn format_bytes_below_kilobyte() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(1), "1 B");
        assert_eq!(format_bytes(999), "999 B");
        assert_eq!(format_bytes(1023), "1023 B");
    }

    #[test]
    fn format_bytes_kilobyte_to_megabyte() {
        assert_eq!(format_bytes(1024), "1.0 KB");
        assert_eq!(format_bytes(1536), "1.5 KB");
        assert_eq!(format_bytes(2_048), "2.0 KB");
        assert_eq!(format_bytes(1024 * 1024 - 1), "1024.0 KB");
    }

    #[test]
    fn format_bytes_megabyte_and_above() {
        assert_eq!(format_bytes(1024 * 1024), "1.0 MB");
        assert_eq!(format_bytes(1024 * 1024 * 5 / 2), "2.5 MB");
        assert_eq!(format_bytes(1024_u64.pow(3)), "1.0 GB");
        assert_eq!(format_bytes(1024_u64.pow(3) * 3), "3.0 GB");
    }

    #[test]
    fn encoded_bytes_only_present_when_done_or_failed() {
        let mut reg = NetworkRegistry::new();
        // Pending: no bytes yet.
        reg.on_request_will_be_sent(&serde_json::json!({
            "requestId": "p",
            "request": {"url": "u", "method": "GET"},
            "timestamp": 0.0,
        }))
        .unwrap();
        assert!(reg.get("p").unwrap().encoded_bytes().is_none());
        assert_eq!(reg.get("p").unwrap().size_label(), "-");

        // Promote to Done: bytes available.
        reg.on_response_received(&serde_json::json!({
            "requestId": "p",
            "response": {"status": 200, "mimeType": "application/json", "headers": {}},
        }))
        .unwrap();
        reg.on_loading_finished(&serde_json::json!({
            "requestId": "p",
            "encodedDataLength": 4096.0,
            "timestamp": 1.0,
        }))
        .unwrap();
        assert_eq!(reg.get("p").unwrap().encoded_bytes(), Some(4096));
        assert_eq!(reg.get("p").unwrap().size_label(), "4.0 KB");
    }

    #[test]
    fn failed_request_reports_zero_bytes() {
        let mut reg = NetworkRegistry::new();
        reg.on_request_will_be_sent(&serde_json::json!({
            "requestId": "f",
            "request": {"url": "u", "method": "GET"},
            "timestamp": 0.0,
        }))
        .unwrap();
        reg.on_loading_failed(&serde_json::json!({
            "requestId": "f",
            "errorText": "net::ERR_FAILED",
        }))
        .unwrap();
        assert_eq!(reg.get("f").unwrap().encoded_bytes(), Some(0));
        assert_eq!(reg.get("f").unwrap().size_label(), "0 B");
    }

    #[test]
    fn iter_filtered_empty_query_matches_all() {
        let mut reg = NetworkRegistry::new();
        let urls = [
            "https://api.example.com/users",
            "https://cdn.example.com/logo.png",
            "https://other.dev/x",
        ];
        for (i, u) in urls.iter().enumerate() {
            reg.on_request_will_be_sent(&serde_json::json!({
                "requestId": format!("r{i}"),
                "request": {"url": u, "method": "GET"},
                "timestamp": 0.0,
            }))
            .unwrap();
        }
        assert_eq!(reg.iter_filtered("").count(), 3);
        assert_eq!(reg.iter_filtered("   ").count(), 3);
    }

    #[test]
    fn iter_filtered_url_substring_case_insensitive() {
        let mut reg = NetworkRegistry::new();
        for (i, u) in [
            "https://api.example.com/Users",
            "https://api.example.com/posts",
            "https://CDN.example.com/logo.png",
        ]
        .iter()
        .enumerate()
        {
            reg.on_request_will_be_sent(&serde_json::json!({
                "requestId": format!("r{i}"),
                "request": {"url": u, "method": "GET"},
                "timestamp": 0.0,
            }))
            .unwrap();
        }
        let matches: Vec<_> = reg.iter_filtered("users").map(|r| r.url.clone()).collect();
        assert_eq!(matches, vec!["https://api.example.com/Users"]);
        // CDN matches case-insensitively regardless of source casing.
        assert_eq!(reg.iter_filtered("cdn").count(), 1);
        assert_eq!(reg.iter_filtered("EXAMPLE").count(), 3);
    }

    #[test]
    fn iter_filtered_method_match() {
        let mut reg = NetworkRegistry::new();
        for (i, (m, u)) in [
            ("GET", "https://a/1"),
            ("POST", "https://a/2"),
            ("DELETE", "https://a/3"),
        ]
        .iter()
        .enumerate()
        {
            reg.on_request_will_be_sent(&serde_json::json!({
                "requestId": format!("r{i}"),
                "request": {"url": u, "method": m},
                "timestamp": 0.0,
            }))
            .unwrap();
        }
        assert_eq!(reg.iter_filtered("post").count(), 1);
        assert_eq!(reg.iter_filtered("DELETE").count(), 1);
    }

    #[test]
    fn iter_filtered_no_match_returns_empty() {
        let mut reg = NetworkRegistry::new();
        reg.on_request_will_be_sent(&serde_json::json!({
            "requestId": "r",
            "request": {"url": "https://a/1", "method": "GET"},
            "timestamp": 0.0,
        }))
        .unwrap();
        assert_eq!(reg.iter_filtered("ghosts").count(), 0);
        assert_eq!(reg.count_filtered("ghosts"), 0);
    }

    #[test]
    fn count_filtered_matches_iter_filtered_len() {
        let mut reg = NetworkRegistry::new();
        for i in 0..5 {
            reg.on_request_will_be_sent(&serde_json::json!({
                "requestId": format!("r{i}"),
                "request": {
                    "url": format!("https://a/{}", if i % 2 == 0 { "even" } else { "odd" }),
                    "method": "GET",
                },
                "timestamp": 0.0,
            }))
            .unwrap();
        }
        assert_eq!(reg.count_filtered("even"), 3);
        assert_eq!(
            reg.count_filtered("even"),
            reg.iter_filtered("even").count()
        );
    }

    #[test]
    fn total_bytes_sums_only_completed() {
        let mut reg = NetworkRegistry::new();
        let send = |reg: &mut NetworkRegistry, id: &str| {
            reg.on_request_will_be_sent(&serde_json::json!({
                "requestId": id,
                "request": {"url": "u", "method": "GET"},
                "timestamp": 0.0,
            }))
            .unwrap();
        };
        send(&mut reg, "a");
        send(&mut reg, "b");
        send(&mut reg, "c");
        // a: complete with 1KB.
        reg.on_response_received(&serde_json::json!({
            "requestId": "a",
            "response": {"status": 200, "mimeType": "x", "headers": {}},
        }))
        .unwrap();
        reg.on_loading_finished(&serde_json::json!({
            "requestId": "a",
            "encodedDataLength": 1024.0,
            "timestamp": 1.0,
        }))
        .unwrap();
        // b: complete with 2KB.
        reg.on_response_received(&serde_json::json!({
            "requestId": "b",
            "response": {"status": 200, "mimeType": "x", "headers": {}},
        }))
        .unwrap();
        reg.on_loading_finished(&serde_json::json!({
            "requestId": "b",
            "encodedDataLength": 2048.0,
            "timestamp": 1.0,
        }))
        .unwrap();
        // c: left pending -- must NOT contribute.
        assert_eq!(reg.total_bytes(), 3072);
    }

    #[test]
    fn initiator_captured_from_top_stack_frame() {
        let mut reg = NetworkRegistry::new();
        let payload = serde_json::json!({
            "requestId": "r1",
            "request": {"url": "https://api/x", "method": "GET"},
            "timestamp": 1.0,
            "initiator": {
                "type": "script",
                "stack": {
                    "callFrames": [
                        {"url": "app.bundle.js", "lineNumber": 42, "columnNumber": 4, "functionName": "fetchUser"},
                        {"url": "app.bundle.js", "lineNumber": 100, "columnNumber": 0, "functionName": "main"}
                    ]
                }
            }
        });
        reg.on_request_will_be_sent(&payload).unwrap();
        let initiator = reg.get("r1").unwrap().initiator.as_ref().unwrap();
        assert_eq!(initiator.url, "app.bundle.js");
        assert_eq!(initiator.line, 42);
        assert_eq!(initiator.column, 4);
        assert_eq!(initiator.function_name, "fetchUser");
    }

    #[test]
    fn initiator_absent_for_parser_or_other_types() {
        let mut reg = NetworkRegistry::new();
        // No `initiator` field at all.
        reg.on_request_will_be_sent(&serde_json::json!({
            "requestId": "a",
            "request": {"url": "u", "method": "GET"},
            "timestamp": 0.0,
        }))
        .unwrap();
        assert!(reg.get("a").unwrap().initiator.is_none());

        // Parser-initiated -- no stack.
        reg.on_request_will_be_sent(&serde_json::json!({
            "requestId": "b",
            "request": {"url": "u", "method": "GET"},
            "timestamp": 0.0,
            "initiator": {"type": "parser", "url": "index.html"},
        }))
        .unwrap();
        assert!(reg.get("b").unwrap().initiator.is_none());
    }

    #[test]
    fn initiator_absent_when_call_frames_empty() {
        let mut reg = NetworkRegistry::new();
        reg.on_request_will_be_sent(&serde_json::json!({
            "requestId": "e",
            "request": {"url": "u", "method": "GET"},
            "timestamp": 0.0,
            "initiator": {
                "type": "script",
                "stack": {"callFrames": []}
            }
        }))
        .unwrap();
        assert!(reg.get("e").unwrap().initiator.is_none());
    }

    #[test]
    fn initiator_skipped_when_top_frame_url_is_blank() {
        // Hermes occasionally emits a frame skeleton without a real
        // URL when symbolication failed; we drop the chip rather than
        // dangle a click that goes nowhere.
        let mut reg = NetworkRegistry::new();
        reg.on_request_will_be_sent(&serde_json::json!({
            "requestId": "blank",
            "request": {"url": "u", "method": "GET"},
            "timestamp": 0.0,
            "initiator": {
                "type": "script",
                "stack": {
                    "callFrames": [
                        {"url": "", "lineNumber": 0, "columnNumber": 0, "functionName": ""}
                    ]
                }
            }
        }))
        .unwrap();
        assert!(reg.get("blank").unwrap().initiator.is_none());
    }

    #[test]
    fn initiator_function_name_defaults_to_empty_string() {
        let mut reg = NetworkRegistry::new();
        reg.on_request_will_be_sent(&serde_json::json!({
            "requestId": "anon",
            "request": {"url": "u", "method": "GET"},
            "timestamp": 0.0,
            "initiator": {
                "type": "script",
                "stack": {
                    "callFrames": [
                        {"url": "app.js", "lineNumber": 1, "columnNumber": 0}
                    ]
                }
            }
        }))
        .unwrap();
        let initiator = reg.get("anon").unwrap().initiator.as_ref().unwrap();
        assert_eq!(initiator.function_name, "");
    }

    fn req_with_kind(reg: &mut NetworkRegistry, id: &str, kind: &str) {
        reg.on_request_will_be_sent(&serde_json::json!({
            "requestId": id,
            "request": {"url": format!("https://a/{id}"), "method": "GET"},
            "type": kind,
            "timestamp": 0.0,
        }))
        .unwrap();
    }

    #[test]
    fn is_api_call_for_xhr_fetch_websocket_eventsource() {
        let mut reg = NetworkRegistry::new();
        for (id, kind) in [
            ("a", "XHR"),
            ("b", "Fetch"),
            ("c", "WebSocket"),
            ("d", "EventSource"),
        ] {
            req_with_kind(&mut reg, id, kind);
        }
        for id in ["a", "b", "c", "d"] {
            assert!(reg.get(id).unwrap().is_api_call(), "{id} should be API");
        }
    }

    #[test]
    fn is_api_call_false_for_static_assets() {
        let mut reg = NetworkRegistry::new();
        for (id, kind) in [
            ("doc", "Document"),
            ("css", "Stylesheet"),
            ("js", "Script"),
            ("img", "Image"),
            ("font", "Font"),
            ("other", "Other"),
        ] {
            req_with_kind(&mut reg, id, kind);
        }
        for id in ["doc", "css", "js", "img", "font", "other"] {
            assert!(!reg.get(id).unwrap().is_api_call(), "{id} should be asset");
        }
    }

    #[test]
    fn iter_filtered_kinds_false_passes_through_to_iter_filtered() {
        let mut reg = NetworkRegistry::new();
        req_with_kind(&mut reg, "a", "XHR");
        req_with_kind(&mut reg, "b", "Image");
        // api_only=false: nothing is hidden.
        let ids: Vec<_> = reg
            .iter_filtered_kinds("", false)
            .map(|r| r.id.clone())
            .collect();
        assert_eq!(ids, vec!["a".to_string(), "b".to_string()]);
    }

    #[test]
    fn iter_filtered_kinds_api_only_hides_assets() {
        let mut reg = NetworkRegistry::new();
        req_with_kind(&mut reg, "api", "XHR");
        req_with_kind(&mut reg, "asset", "Image");
        req_with_kind(&mut reg, "ws", "WebSocket");
        let ids: Vec<_> = reg
            .iter_filtered_kinds("", true)
            .map(|r| r.id.clone())
            .collect();
        assert_eq!(ids, vec!["api".to_string(), "ws".to_string()]);
    }

    #[test]
    fn iter_filtered_kinds_combines_with_text_query() {
        let mut reg = NetworkRegistry::new();
        req_with_kind(&mut reg, "users", "XHR");
        req_with_kind(&mut reg, "posts", "Fetch");
        req_with_kind(&mut reg, "logo", "Image");
        // text matches "users" + "posts" (URL contains "a/" + id); narrow
        // to "user" -- only "users" matches. api_only is satisfied so it
        // survives.
        let ids: Vec<_> = reg
            .iter_filtered_kinds("user", true)
            .map(|r| r.id.clone())
            .collect();
        assert_eq!(ids, vec!["users".to_string()]);
    }

    #[test]
    fn count_filtered_kinds_matches_iter() {
        let mut reg = NetworkRegistry::new();
        req_with_kind(&mut reg, "a", "XHR");
        req_with_kind(&mut reg, "b", "Image");
        req_with_kind(&mut reg, "c", "Fetch");
        assert_eq!(reg.count_filtered_kinds("", true), 2);
        assert_eq!(
            reg.count_filtered_kinds("", true),
            reg.iter_filtered_kinds("", true).count()
        );
    }

    #[test]
    fn set_response_body_stores_text() {
        let mut reg = NetworkRegistry::new();
        req_with_kind(&mut reg, "r", "Fetch");
        assert!(reg.get("r").unwrap().body.is_none());
        reg.set_response_body("r", "{\"ok\":true}", false).unwrap();
        let body = reg.get("r").unwrap().body.as_ref().unwrap();
        assert_eq!(body.data, "{\"ok\":true}");
        assert!(!body.base64_encoded);
    }

    #[test]
    fn set_response_body_unknown_id_is_noop() {
        let mut reg = NetworkRegistry::new();
        assert!(reg.set_response_body("ghost", "x", false).is_none());
    }

    #[test]
    fn response_body_preview_compacts_json_whitespace() {
        let body = ResponseBody {
            data: "{\n  \"name\": \"Pete\",\n  \"age\": 31\n}".to_string(),
            base64_encoded: false,
        };
        assert_eq!(body.preview(120), "{ \"name\": \"Pete\", \"age\": 31 }");
    }

    #[test]
    fn response_body_preview_truncates_long_text() {
        let body = ResponseBody {
            data: "x".repeat(500),
            base64_encoded: false,
        };
        let p = body.preview(80);
        assert!(p.ends_with("..."));
        assert_eq!(p.chars().count(), 80 + 3);
    }

    #[test]
    fn response_body_preview_summarises_binary() {
        // 4096 base64 chars decode to ~3072 bytes.
        let body = ResponseBody {
            data: "A".repeat(4096),
            base64_encoded: true,
        };
        assert_eq!(body.preview(120), "(binary, 3.0 KB)");
    }
}
