//! Bridge between the gpui UI thread and the async CDP debugger.
//!
//! gpui has its own executor; tokio-driven WebSocket I/O can't run on it
//! directly. We solve that by spawning a dedicated OS thread that owns a
//! `current_thread` tokio runtime. The UI sends commands to that thread
//! over a `std::sync::mpsc` channel; the worker pushes events back over
//! another `std::sync::mpsc`. The UI polls the receivers periodically via
//! a gpui timer.
//!
//! No async leaks into the UI module beyond the polling loop.

use std::collections::HashMap;
use std::sync::mpsc::{Receiver, Sender};
use std::sync::Arc;
use std::thread;

use console::{entry_from_console_api_called, LogLevel, SourceLocation};
use debugger::breakpoints::BreakpointId;
use debugger::cdp::{
    debugger_enable, debugger_pause, debugger_resume, debugger_step_into, debugger_step_out,
    debugger_step_over, evaluate_on_call_frame, get_properties, network_enable,
    network_get_response_body, page_capture_screenshot, page_enable, performance_enable,
    performance_get_metrics, remove_breakpoint, runtime_enable, set_breakpoint_by_url, CdpMessage,
};
use debugger::metro::{fetch_source, scan_localhost};
use debugger::scripts::Script;
use debugger::transport::CdpTransport;
use inspector::{CallStack, Property, RemoteValue};
use serde_json::Value;
use tokio::sync::Mutex;
use tracing::{debug, info, warn};

/// Commands the UI sends to the worker thread.
#[derive(Debug, Clone)]
pub enum DebuggerCommand {
    /// Scan localhost, pick the first target, connect, enable Runtime + Debugger.
    Connect,
    /// Tear down the active connection (best effort).
    Disconnect,
    /// Fetch a source resource by URL and emit it back as
    /// [`DebuggerEvent::SourceFetched`]. Used to load script bodies and
    /// `.map` files referenced by `Debugger.scriptParsed`.
    FetchSource {
        url: String,
    },
    /// Set a breakpoint by source URL and line. Worker sends
    /// `Debugger.setBreakpointByUrl`; on response the registry is updated
    /// via [`DebuggerEvent::BreakpointSet`] carrying the matching local id.
    SetBreakpoint {
        local: BreakpointId,
        url: String,
        line: u32,
        column: Option<u32>,
        condition: Option<String>,
    },
    /// Remove a breakpoint by its server-assigned id.
    RemoveBreakpoint {
        server_id: String,
    },
    /// Fetch properties of a CDP `RemoteObject`. `tag` is an opaque token
    /// the UI uses to match the response to the right scope/property
    /// expansion (returned in [`DebuggerEvent::Properties`]).
    GetProperties {
        tag: u64,
        object_id: String,
        own_properties: bool,
    },
    /// Evaluate an expression in the context of a paused call frame.
    /// Used for watch expressions. Result emitted as [`DebuggerEvent::WatchEvaluated`].
    EvaluateWatch {
        tag: u64,
        call_frame_id: String,
        expression: String,
    },
    /// Evaluate an identifier in the context of a paused call frame for
    /// inline value display. Result emitted as
    /// [`DebuggerEvent::InlineEvaluated`].
    EvaluateInline {
        ident: String,
        call_frame_id: String,
    },
    /// Fetch one snapshot of `Performance.getMetrics`. Result emitted as
    /// [`DebuggerEvent::PerformanceMetrics`].
    GetPerformanceMetrics,
    /// Capture one PNG screenshot via `Page.captureScreenshot`. Result
    /// emitted as [`DebuggerEvent::ScreenshotCaptured`] with the
    /// base64-encoded payload.
    CaptureScreenshot,
    /// Fetch the response body for a finished network request via
    /// `Network.getResponseBody`. Result emitted as
    /// [`DebuggerEvent::ResponseBody`] keyed by the same request id.
    GetResponseBody {
        request_id: String,
    },
    /// Step controls -- map directly to CDP `Debugger.*` methods.
    Resume,
    StepOver,
    StepInto,
    StepOut,
    Pause,
}

/// Events the worker thread pushes back to the UI.
#[derive(Debug, Clone)]
pub enum DebuggerEvent {
    /// Connection state changed.
    State(ConnectionState),
    /// A console log entry was received.
    Log {
        level: LogLevel,
        message: String,
        location: Option<SourceLocation>,
    },
    /// A `Debugger.scriptParsed` event was parsed into a [`Script`].
    ScriptParsed(Script),
    /// Result of a [`DebuggerCommand::FetchSource`] request.
    SourceFetched {
        url: String,
        body: Result<String, String>,
    },
    /// `Debugger.setBreakpointByUrl` response received. Carries the local
    /// id we issued the request with so the UI can attach the server id.
    BreakpointSet {
        local: BreakpointId,
        server_id: String,
        line: Option<u32>,
    },
    /// `Debugger.breakpointResolved` event -- runtime relocated breakpoint.
    BreakpointResolved { server_id: String, line: u32 },
    /// `Debugger.paused` -- runtime hit a breakpoint or stepped. The raw
    /// call-frame array is decoded into a typed [`CallStack`].
    /// `hit_breakpoints` is the server-id list the runtime attributes
    /// the pause to. Empty for step / pause / exception pauses; one or
    /// more ids when the pause is due to a real breakpoint. The UI
    /// folds it into the registry to drive the sidebar hit-count.
    Paused {
        reason: String,
        call_stack: CallStack,
        hit_breakpoints: Vec<String>,
    },
    /// `Debugger.resumed` -- execution continued.
    Resumed,
    /// Result of [`DebuggerCommand::GetProperties`].
    Properties { tag: u64, properties: Vec<Property> },
    /// Result of [`DebuggerCommand::EvaluateWatch`].
    WatchEvaluated {
        tag: u64,
        result: Result<RemoteValue, String>,
    },
    /// Result of [`DebuggerCommand::EvaluateInline`]. The ident is echoed
    /// back so the UI can drop the result into the right pill slot.
    InlineEvaluated {
        ident: String,
        result: Result<RemoteValue, String>,
    },
    /// Raw `Network.*` event passed through to the UI for the
    /// [`network::NetworkRegistry`] to apply. Method is the CDP method
    /// name (e.g. "Network.requestWillBeSent"); params is the unparsed
    /// payload.
    NetworkEvent {
        method: String,
        params: serde_json::Value,
    },
    /// Snapshot from `Performance.getMetrics`. Each entry is `(name, value)`.
    PerformanceMetrics(Vec<(String, f64)>),
    /// Result of [`DebuggerCommand::CaptureScreenshot`]. Carries the raw
    /// base64-encoded PNG payload as it arrived from CDP; UI decodes.
    ScreenshotCaptured { data_base64: String },
    /// Result of [`DebuggerCommand::GetResponseBody`]. `request_id`
    /// echoes the request whose body this is; `base64_encoded` flags
    /// binary payloads.
    ResponseBody {
        request_id: String,
        body: String,
        base64_encoded: bool,
    },
}

/// Coarse connection state. Detailed CDP state lives in the worker.
#[derive(Debug, Clone)]
pub enum ConnectionState {
    Disconnected,
    Scanning,
    Connecting { ws_url: String },
    Connected { ws_url: String },
    Failed { reason: String },
}

/// Handle to a spawned debugger worker thread.
pub struct DebuggerBridge {
    pub commands: Sender<DebuggerCommand>,
    pub events: Receiver<DebuggerEvent>,
}

/// Spawn the worker thread and return a [`DebuggerBridge`] for the UI to use.
pub fn spawn() -> DebuggerBridge {
    let (cmd_tx, cmd_rx) = std::sync::mpsc::channel::<DebuggerCommand>();
    let (evt_tx, evt_rx) = std::sync::mpsc::channel::<DebuggerEvent>();

    thread::Builder::new()
        .name("atomio-cdp".into())
        .spawn(move || {
            let runtime = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    let _ = evt_tx.send(DebuggerEvent::State(ConnectionState::Failed {
                        reason: format!("tokio runtime init failed: {e}"),
                    }));
                    return;
                }
            };
            runtime.block_on(worker_loop(cmd_rx, evt_tx));
        })
        .expect("failed to spawn atomio-cdp thread");

    DebuggerBridge {
        commands: cmd_tx,
        events: evt_rx,
    }
}

/// What a pending CDP request expects back. One enum unifies what used to
/// be six parallel `HashMap`s keyed by request id; a single lookup in the
/// response handler picks the right route. Eliminates the possibility of
/// silently misrouting a response when two maps somehow share an id, and
/// keeps the bookkeeping in one place when adding new request kinds.
#[derive(Debug)]
enum PendingRequest {
    /// `Debugger.setBreakpointByUrl` — carries the local id we tagged the
    /// breakpoint with on send.
    Breakpoint(BreakpointId),
    /// `Runtime.getProperties` — caller-supplied tag (UI keys it to an
    /// `objectId` in its own map).
    Properties(u64),
    /// `Debugger.evaluateOnCallFrame` for a watch expression — caller tag
    /// (UI keys it to a watch index).
    Watch(u64),
    /// `Debugger.evaluateOnCallFrame` for an inline value — identifier
    /// name being evaluated.
    Inline(String),
    /// `Performance.getMetrics` — no payload; presence == "this is a
    /// metrics response".
    Metrics,
    /// `Page.captureScreenshot` — no payload; presence == "this is a
    /// screenshot response".
    Screenshot,
    /// `Network.getResponseBody` — carries the request id whose body
    /// this response delivers, so the UI can store it on the right row.
    ResponseBody(String),
}

/// Pending CDP requests, keyed by request id. Drained in the response
/// handler when matching ids arrive on the wire.
type Pending = Arc<Mutex<HashMap<u64, PendingRequest>>>;

/// The worker's async main loop. One outstanding CDP connection at a time.
async fn worker_loop(cmd_rx: Receiver<DebuggerCommand>, evt_tx: Sender<DebuggerEvent>) {
    // Transport held in Arc so command handlers and the event forwarder can
    // both reach it. `None` until Connect succeeds; cleared on Disconnect.
    let transport: Arc<Mutex<Option<Arc<CdpTransport>>>> = Arc::new(Mutex::new(None));
    let pending: Pending = Arc::new(Mutex::new(HashMap::new()));

    loop {
        // Block on a command from the UI. Channel close = shutdown.
        let cmd = match cmd_rx.recv() {
            Ok(c) => c,
            Err(_) => return,
        };

        match cmd {
            DebuggerCommand::Disconnect => {
                info!(target: "atomio::bridge", "disconnect requested");
                *transport.lock().await = None;
                pending.lock().await.clear();
                let _ = evt_tx.send(DebuggerEvent::State(ConnectionState::Disconnected));
            }
            DebuggerCommand::FetchSource { url } => {
                debug!(target: "atomio::bridge", url = %url, "fetch source");
                let evt_tx = evt_tx.clone();
                tokio::spawn(async move {
                    let body = fetch_source(&url).await;
                    let _ = evt_tx.send(DebuggerEvent::SourceFetched { url, body });
                });
            }
            DebuggerCommand::Connect => {
                connect(&transport, &pending, &evt_tx).await;
            }
            DebuggerCommand::CaptureScreenshot => {
                let Some(t) = transport.lock().await.clone() else {
                    continue;
                };
                let req = page_capture_screenshot();
                pending
                    .lock()
                    .await
                    .insert(req.id, PendingRequest::Screenshot);
                if let Err(e) = t.send(&req).await {
                    warn!(target: "atomio::bridge", error = %e, "send captureScreenshot failed");
                    pending.lock().await.remove(&req.id);
                }
            }
            DebuggerCommand::GetResponseBody { request_id } => {
                let Some(t) = transport.lock().await.clone() else {
                    continue;
                };
                let req = network_get_response_body(&request_id);
                pending
                    .lock()
                    .await
                    .insert(req.id, PendingRequest::ResponseBody(request_id));
                if let Err(e) = t.send(&req).await {
                    warn!(target: "atomio::bridge", error = %e, "send getResponseBody failed");
                    pending.lock().await.remove(&req.id);
                }
            }
            DebuggerCommand::GetPerformanceMetrics => {
                let Some(t) = transport.lock().await.clone() else {
                    continue;
                };
                let req = performance_get_metrics();
                pending.lock().await.insert(req.id, PendingRequest::Metrics);
                if let Err(e) = t.send(&req).await {
                    warn!(target: "atomio::bridge", error = %e, "send getMetrics failed");
                    pending.lock().await.remove(&req.id);
                }
            }
            DebuggerCommand::SetBreakpoint {
                local,
                url,
                line,
                column,
                condition,
            } => {
                let Some(t) = transport.lock().await.clone() else {
                    warn!(target: "atomio::bridge", "set breakpoint while disconnected");
                    continue;
                };
                let req = set_breakpoint_by_url(&url, line, column, condition.as_deref());
                let req_id = req.id;
                debug!(
                    target: "atomio::bridge",
                    local = ?local,
                    req_id,
                    url = %url,
                    line,
                    "-> setBreakpointByUrl"
                );
                pending
                    .lock()
                    .await
                    .insert(req_id, PendingRequest::Breakpoint(local));
                if let Err(e) = t.send(&req).await {
                    warn!(target: "atomio::bridge", error = %e, "send setBreakpointByUrl failed");
                    pending.lock().await.remove(&req_id);
                }
            }
            DebuggerCommand::RemoveBreakpoint { server_id } => {
                let Some(t) = transport.lock().await.clone() else {
                    continue;
                };
                debug!(target: "atomio::bridge", server_id = %server_id, "-> removeBreakpoint");
                let _ = t.send(&remove_breakpoint(&server_id)).await;
            }
            DebuggerCommand::EvaluateInline {
                ident,
                call_frame_id,
            } => {
                let Some(t) = transport.lock().await.clone() else {
                    continue;
                };
                let req = evaluate_on_call_frame(&call_frame_id, &ident);
                let req_id = req.id;
                pending
                    .lock()
                    .await
                    .insert(req_id, PendingRequest::Inline(ident));
                if let Err(e) = t.send(&req).await {
                    warn!(target: "atomio::bridge", error = %e, "send inline eval failed");
                    pending.lock().await.remove(&req_id);
                }
            }
            DebuggerCommand::EvaluateWatch {
                tag,
                call_frame_id,
                expression,
            } => {
                let Some(t) = transport.lock().await.clone() else {
                    continue;
                };
                let req = evaluate_on_call_frame(&call_frame_id, &expression);
                let req_id = req.id;
                debug!(
                    target: "atomio::bridge",
                    tag,
                    req_id,
                    expression = %expression,
                    "-> evaluateOnCallFrame"
                );
                pending
                    .lock()
                    .await
                    .insert(req_id, PendingRequest::Watch(tag));
                if let Err(e) = t.send(&req).await {
                    warn!(target: "atomio::bridge", error = %e, "send evaluateOnCallFrame failed");
                    pending.lock().await.remove(&req_id);
                }
            }
            DebuggerCommand::GetProperties {
                tag,
                object_id,
                own_properties,
            } => {
                let Some(t) = transport.lock().await.clone() else {
                    continue;
                };
                let req = get_properties(&object_id, own_properties);
                let req_id = req.id;
                debug!(
                    target: "atomio::bridge",
                    tag,
                    req_id,
                    object_id = %object_id,
                    "-> getProperties"
                );
                pending
                    .lock()
                    .await
                    .insert(req_id, PendingRequest::Properties(tag));
                if let Err(e) = t.send(&req).await {
                    warn!(target: "atomio::bridge", error = %e, "send getProperties failed");
                    pending.lock().await.remove(&req_id);
                }
            }
            DebuggerCommand::Resume => send_no_args(&transport, debugger_resume(), "resume").await,
            DebuggerCommand::StepOver => {
                send_no_args(&transport, debugger_step_over(), "stepOver").await
            }
            DebuggerCommand::StepInto => {
                send_no_args(&transport, debugger_step_into(), "stepInto").await
            }
            DebuggerCommand::StepOut => {
                send_no_args(&transport, debugger_step_out(), "stepOut").await
            }
            DebuggerCommand::Pause => send_no_args(&transport, debugger_pause(), "pause").await,
        }
    }
}

/// Helper for fire-and-forget step/pause/resume requests.
async fn send_no_args(
    transport: &Arc<Mutex<Option<Arc<CdpTransport>>>>,
    request: debugger::cdp::CdpRequest,
    label: &str,
) {
    let Some(t) = transport.lock().await.clone() else {
        warn!(target: "atomio::bridge", label, "send while disconnected");
        return;
    };
    debug!(target: "atomio::bridge", label, "-> step/control");
    let _ = t.send(&request).await;
}

/// Establish a CDP connection and spawn the event forwarder.
async fn connect(
    transport_slot: &Arc<Mutex<Option<Arc<CdpTransport>>>>,
    pending: &Pending,
    evt_tx: &Sender<DebuggerEvent>,
) {
    info!(target: "atomio::bridge", "connect requested");
    let _ = evt_tx.send(DebuggerEvent::State(ConnectionState::Scanning));
    let targets = scan_localhost().await;
    if targets.is_empty() {
        let reason = "no Metro targets found on localhost (is `expo start` running with a sim/device booted?)".to_string();
        warn!(target: "atomio::bridge", "{}", reason);
        let _ = evt_tx.send(DebuggerEvent::State(ConnectionState::Failed { reason }));
        return;
    }
    for (base, t) in &targets {
        info!(
            target: "atomio::bridge",
            base = %base,
            id = %t.id,
            title = %t.title,
            desc = %t.description,
            "candidate target"
        );
    }
    let pick = targets
        .iter()
        .find(|(_, t)| !t.title.starts_with("host.exp.Exponent") && !t.description.contains("UI ["))
        .or_else(|| targets.first())
        .cloned();
    let Some((_, target)) = pick else {
        let reason = "target list non-empty but selection failed".to_string();
        warn!(target: "atomio::bridge", "{}", reason);
        let _ = evt_tx.send(DebuggerEvent::State(ConnectionState::Failed { reason }));
        return;
    };
    let ws_url = target.web_socket_debugger_url.clone();
    info!(
        target: "atomio::bridge",
        target_id = %target.id,
        title = %target.title,
        ws_url = %ws_url,
        "picked target"
    );
    let _ = evt_tx.send(DebuggerEvent::State(ConnectionState::Connecting {
        ws_url: ws_url.clone(),
    }));

    let transport = match CdpTransport::connect(&ws_url).await {
        Ok(t) => Arc::new(t),
        Err(e) => {
            warn!(target: "atomio::bridge", error = %e, "transport connect failed");
            let _ = evt_tx.send(DebuggerEvent::State(ConnectionState::Failed {
                reason: e.to_string(),
            }));
            return;
        }
    };

    let _ = transport.send(&runtime_enable()).await;
    let _ = transport.send(&debugger_enable()).await;
    let _ = transport.send(&network_enable()).await;
    let _ = transport.send(&performance_enable()).await;
    let _ = transport.send(&page_enable()).await;

    let _ = evt_tx.send(DebuggerEvent::State(ConnectionState::Connected {
        ws_url: ws_url.clone(),
    }));

    let mut events = transport.subscribe();
    let evt_tx = evt_tx.clone();
    let pending = pending.clone();
    tokio::spawn(async move {
        while let Ok(msg) = events.recv().await {
            match msg {
                CdpMessage::Event { method, params } => match method.as_str() {
                    "Runtime.consoleAPICalled" => {
                        if let Some((level, message, location)) =
                            entry_from_console_api_called(&params)
                        {
                            let _ = evt_tx.send(DebuggerEvent::Log {
                                level,
                                message,
                                location,
                            });
                        }
                    }
                    "Debugger.scriptParsed" => {
                        if let Some(script) = Script::from_script_parsed(&params) {
                            let _ = evt_tx.send(DebuggerEvent::ScriptParsed(script));
                        }
                    }
                    "Debugger.breakpointResolved" => {
                        if let Some((server_id, line)) = parse_breakpoint_resolved(&params) {
                            let _ =
                                evt_tx.send(DebuggerEvent::BreakpointResolved { server_id, line });
                        }
                    }
                    "Debugger.paused" => {
                        let reason = params
                            .get("reason")
                            .and_then(|v| v.as_str())
                            .unwrap_or("other")
                            .to_string();
                        let frames = params
                            .get("callFrames")
                            .cloned()
                            .unwrap_or(Value::Array(vec![]));
                        let call_stack = CallStack::from_cdp(&frames);
                        // CDP `Debugger.paused.hitBreakpoints` is an
                        // array of server breakpoint ids -- one entry
                        // per breakpoint the runtime credits the
                        // pause to. Missing or non-array on
                        // step / pause / exception breaks.
                        let hit_breakpoints: Vec<String> = params
                            .get("hitBreakpoints")
                            .and_then(|v| v.as_array())
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(|v| v.as_str().map(str::to_string))
                                    .collect()
                            })
                            .unwrap_or_default();
                        let _ = evt_tx.send(DebuggerEvent::Paused {
                            reason,
                            call_stack,
                            hit_breakpoints,
                        });
                    }
                    "Debugger.resumed" => {
                        let _ = evt_tx.send(DebuggerEvent::Resumed);
                    }
                    other if other.starts_with("Network.") => {
                        let _ = evt_tx.send(DebuggerEvent::NetworkEvent {
                            method: other.to_string(),
                            params: params.clone(),
                        });
                    }
                    _ => {}
                },
                CdpMessage::Response { id, result } => {
                    // Single lookup routes to the right handler. If id
                    // isn't pending we just drop the response (could be
                    // an enable/handshake ack we don't track).
                    let Some(entry) = pending.lock().await.remove(&id) else {
                        continue;
                    };
                    match entry {
                        PendingRequest::Breakpoint(local) => match result {
                            Ok(value) => {
                                if let Some((server_id, line)) =
                                    parse_set_breakpoint_response(&value)
                                {
                                    let _ = evt_tx.send(DebuggerEvent::BreakpointSet {
                                        local,
                                        server_id,
                                        line,
                                    });
                                }
                            }
                            Err(e) => {
                                warn!(
                                    target: "atomio::bridge",
                                    code = e.code,
                                    msg = %e.message,
                                    "setBreakpointByUrl error"
                                );
                            }
                        },
                        PendingRequest::Properties(tag) => match result {
                            Ok(value) => {
                                let properties = Property::parse_response(&value);
                                let _ = evt_tx.send(DebuggerEvent::Properties { tag, properties });
                            }
                            Err(e) => {
                                warn!(
                                    target: "atomio::bridge",
                                    code = e.code,
                                    msg = %e.message,
                                    "getProperties error"
                                );
                            }
                        },
                        PendingRequest::Watch(tag) => {
                            let result = decode_evaluate(result);
                            let _ = evt_tx.send(DebuggerEvent::WatchEvaluated { tag, result });
                        }
                        PendingRequest::Inline(ident) => {
                            let result = decode_evaluate(result);
                            let _ = evt_tx.send(DebuggerEvent::InlineEvaluated { ident, result });
                        }
                        PendingRequest::Metrics => {
                            if let Ok(value) = result {
                                let metrics = parse_metrics(&value);
                                let _ = evt_tx.send(DebuggerEvent::PerformanceMetrics(metrics));
                            }
                        }
                        PendingRequest::Screenshot => {
                            if let Ok(value) = result {
                                if let Some(data) = value.get("data").and_then(|v| v.as_str()) {
                                    let _ = evt_tx.send(DebuggerEvent::ScreenshotCaptured {
                                        data_base64: data.to_string(),
                                    });
                                }
                            }
                        }
                        PendingRequest::ResponseBody(request_id) => match result {
                            Ok(value) => {
                                let body = value
                                    .get("body")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("")
                                    .to_string();
                                let base64_encoded = value
                                    .get("base64Encoded")
                                    .and_then(|v| v.as_bool())
                                    .unwrap_or(false);
                                let _ = evt_tx.send(DebuggerEvent::ResponseBody {
                                    request_id,
                                    body,
                                    base64_encoded,
                                });
                            }
                            Err(e) => {
                                warn!(
                                    target: "atomio::bridge",
                                    code = e.code,
                                    msg = %e.message,
                                    "getResponseBody error"
                                );
                            }
                        },
                    }
                }
            }
        }
    });

    *transport_slot.lock().await = Some(transport);
}

/// Pull `breakpointId` and the first resolved line out of a
/// `Debugger.setBreakpointByUrl` success response.
/// Decode a `Performance.getMetrics` response shape:
/// `{ metrics: [{ name, value }, ...] }`.
fn parse_metrics(value: &Value) -> Vec<(String, f64)> {
    let Some(arr) = value.get("metrics").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|m| {
            let name = m.get("name")?.as_str()?.to_string();
            let val = m.get("value")?.as_f64()?;
            Some((name, val))
        })
        .collect()
}

/// Decode a `Debugger.evaluateOnCallFrame` response into a Result. Both
/// watch and inline-value paths share this shape.
fn decode_evaluate(result: Result<Value, debugger::cdp::CdpError>) -> Result<RemoteValue, String> {
    match result {
        Ok(value) => {
            if let Some(exc) = value.get("exceptionDetails") {
                let msg = exc
                    .get("text")
                    .and_then(|v| v.as_str())
                    .unwrap_or("evaluation error")
                    .to_string();
                Err(msg)
            } else if let Some(rv) = value.get("result") {
                Ok(RemoteValue::from_cdp(rv))
            } else {
                Err("malformed evaluate response".to_string())
            }
        }
        Err(e) => Err(format!("CDP error {}: {}", e.code, e.message)),
    }
}

fn parse_set_breakpoint_response(value: &Value) -> Option<(String, Option<u32>)> {
    let server_id = value.get("breakpointId")?.as_str()?.to_string();
    let line = value
        .get("locations")
        .and_then(|l| l.as_array())
        .and_then(|arr| arr.first())
        .and_then(|loc| loc.get("lineNumber"))
        .and_then(|v| v.as_u64())
        .map(|n| n as u32);
    Some((server_id, line))
}

/// Extract `breakpointId` + resolved line from a `Debugger.breakpointResolved` event.
fn parse_breakpoint_resolved(params: &Value) -> Option<(String, u32)> {
    let server_id = params.get("breakpointId")?.as_str()?.to_string();
    let line = params
        .get("location")
        .and_then(|loc| loc.get("lineNumber"))
        .and_then(|v| v.as_u64())? as u32;
    Some((server_id, line))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_set_breakpoint_with_locations() {
        let v = serde_json::json!({
            "breakpointId": "srv-1",
            "locations": [{"scriptId": "42", "lineNumber": 17, "columnNumber": 0}]
        });
        let (id, line) = parse_set_breakpoint_response(&v).unwrap();
        assert_eq!(id, "srv-1");
        assert_eq!(line, Some(17));
    }

    #[test]
    fn parse_set_breakpoint_no_locations() {
        let v = serde_json::json!({"breakpointId": "srv-1", "locations": []});
        let (id, line) = parse_set_breakpoint_response(&v).unwrap();
        assert_eq!(id, "srv-1");
        assert!(line.is_none());
    }

    #[test]
    fn parse_breakpoint_resolved_event() {
        let p = serde_json::json!({
            "breakpointId": "srv-2",
            "location": {"scriptId": "1", "lineNumber": 99, "columnNumber": 4}
        });
        let (id, line) = parse_breakpoint_resolved(&p).unwrap();
        assert_eq!(id, "srv-2");
        assert_eq!(line, 99);
    }

    #[test]
    fn parse_breakpoint_resolved_missing_line() {
        let p = serde_json::json!({"breakpointId": "x"});
        assert!(parse_breakpoint_resolved(&p).is_none());
    }

    #[test]
    fn parse_metrics_basic() {
        let v = serde_json::json!({
            "metrics": [
                {"name": "Frames", "value": 60.0},
                {"name": "Heap", "value": 1234.5}
            ]
        });
        let m = parse_metrics(&v);
        assert_eq!(m.len(), 2);
        assert_eq!(m[0].0, "Frames");
        assert!((m[1].1 - 1234.5).abs() < 0.01);
    }

    #[test]
    fn parse_metrics_missing_returns_empty() {
        assert!(parse_metrics(&serde_json::json!({})).is_empty());
    }

    #[test]
    fn pending_map_routes_each_variant_independently() {
        // Each variant gets its own request id and survives lookup of the
        // others. Catches regressions where the response handler shared
        // state across kinds.
        let mut p: HashMap<u64, PendingRequest> = HashMap::new();
        p.insert(1, PendingRequest::Breakpoint(BreakpointId(7)));
        p.insert(2, PendingRequest::Properties(42));
        p.insert(3, PendingRequest::Watch(11));
        p.insert(4, PendingRequest::Inline("foo".to_string()));
        p.insert(5, PendingRequest::Metrics);
        p.insert(6, PendingRequest::Screenshot);
        p.insert(7, PendingRequest::ResponseBody("req-9".to_string()));

        assert!(
            matches!(p.remove(&1), Some(PendingRequest::Breakpoint(b)) if b == BreakpointId(7))
        );
        assert!(matches!(p.remove(&2), Some(PendingRequest::Properties(42))));
        assert!(matches!(p.remove(&3), Some(PendingRequest::Watch(11))));
        assert!(matches!(p.remove(&4), Some(PendingRequest::Inline(s)) if s == "foo"));
        assert!(matches!(p.remove(&5), Some(PendingRequest::Metrics)));
        assert!(matches!(p.remove(&6), Some(PendingRequest::Screenshot)));
        assert!(matches!(p.remove(&7), Some(PendingRequest::ResponseBody(r)) if r == "req-9"));
        assert!(p.is_empty());
        // Unknown id is a no-op — response handler relies on this.
        assert!(p.remove(&99).is_none());
    }

    #[test]
    fn pending_map_insert_collision_overwrites() {
        // Two inserts at the same id => second wins. Request ids come from
        // a global atomic counter so this can't happen in practice, but
        // the test documents the behaviour explicitly.
        let mut p: HashMap<u64, PendingRequest> = HashMap::new();
        p.insert(1, PendingRequest::Metrics);
        p.insert(1, PendingRequest::Screenshot);
        assert!(matches!(p.remove(&1), Some(PendingRequest::Screenshot)));
    }
}
