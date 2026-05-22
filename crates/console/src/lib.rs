//! Console log model for atomio.
//!
//! [`Console`] is a ring-buffered list of [`LogEntry`] records produced by
//! the running app under debug. Each entry carries a [`LogLevel`], a
//! pre-formatted message string, an optional source location, and a
//! monotonic sequence number so the UI can stable-key entries across
//! re-renders.
//!
//! The crate is **pure model** -- no gpui, no async, no I/O. Higher layers
//! feed it [`LogEntry`] values parsed from CDP `Runtime.consoleAPICalled`
//! events, and the UI reads its `entries()` slice for rendering.
//!
//! ### Capacity
//!
//! The console is bounded by [`Console::with_capacity`] (default 5000 in
//! [`Console::new`]). When full, the oldest entry is dropped on push --
//! same model as a circular buffer. Sequence numbers are never reused, so
//! the UI can detect "you missed N entries" by gap detection if needed.

use serde_json::Value;

/// Severity level of a console entry, mirroring CDP `Runtime.consoleAPICalled.type`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LogLevel {
    Log,
    Info,
    Warn,
    Error,
    Debug,
    Trace,
}

impl LogLevel {
    /// Parse a CDP console type string. Unknown values fall back to `Log`.
    pub fn from_cdp(s: &str) -> Self {
        match s {
            "info" => LogLevel::Info,
            "warning" | "warn" => LogLevel::Warn,
            "error" => LogLevel::Error,
            "debug" => LogLevel::Debug,
            "trace" => LogLevel::Trace,
            _ => LogLevel::Log,
        }
    }

    /// Short single-letter tag for compact UI rendering ("L", "W", "E"...).
    pub fn tag(&self) -> &'static str {
        match self {
            LogLevel::Log => "LOG",
            LogLevel::Info => "INF",
            LogLevel::Warn => "WRN",
            LogLevel::Error => "ERR",
            LogLevel::Debug => "DBG",
            LogLevel::Trace => "TRC",
        }
    }
}

/// Severity filter for the console pane. Each variant defines which log
/// levels pass through [`Console::iter_filtered`]. Three presets cover the
/// real-world debugging modes -- richer fine-grained toggling can land
/// later if it turns out to be needed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LevelFilter {
    /// Default. Every entry shows.
    #[default]
    All,
    /// Only `Error` and `Warn` -- "show me what's broken".
    ErrorsAndWarnings,
    /// Only `Error` -- the strictest preset.
    ErrorsOnly,
}

impl LevelFilter {
    /// True when an entry with `level` should be visible.
    pub fn includes(self, level: LogLevel) -> bool {
        match self {
            LevelFilter::All => true,
            LevelFilter::ErrorsAndWarnings => {
                matches!(level, LogLevel::Error | LogLevel::Warn)
            }
            LevelFilter::ErrorsOnly => matches!(level, LogLevel::Error),
        }
    }

    /// Short label for the pane header chip.
    pub fn label(self) -> &'static str {
        match self {
            LevelFilter::All => "all",
            LevelFilter::ErrorsAndWarnings => "errors+warnings",
            LevelFilter::ErrorsOnly => "errors",
        }
    }
}

/// Optional source location attached to a log entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceLocation {
    /// Source URL or file path (whatever the CDP event reports).
    pub url: String,
    /// Zero-based line number.
    pub line: u32,
    /// Zero-based column number.
    pub column: u32,
}

/// A single console entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogEntry {
    /// Monotonic sequence number assigned by [`Console::push`]. Unique within
    /// a `Console` instance for its lifetime, even after wrap-around eviction.
    pub seq: u64,
    pub level: LogLevel,
    /// Pre-formatted message body (joined args, with simple value formatting).
    pub message: String,
    pub location: Option<SourceLocation>,
}

/// Format a CDP `Runtime.RemoteObject` argument into a display string.
///
/// CDP encodes console.log args as `{type, value, description, ...}`. We
/// pull `value` (for primitives) or `description` (for objects/functions).
pub fn format_remote_object(arg: &Value) -> String {
    if let Some(v) = arg.get("value") {
        match v {
            Value::String(s) => s.clone(),
            Value::Number(n) => n.to_string(),
            Value::Bool(b) => b.to_string(),
            Value::Null => "null".into(),
            other => other.to_string(),
        }
    } else if let Some(desc) = arg.get("description").and_then(|v| v.as_str()) {
        desc.to_string()
    } else if let Some(t) = arg.get("type").and_then(|v| v.as_str()) {
        format!("[{t}]")
    } else {
        "<unknown>".into()
    }
}

/// Build a [`LogEntry`] from a parsed CDP `Runtime.consoleAPICalled` event payload.
///
/// Returns `None` when the params object is missing required fields. The
/// caller still needs to feed it into a [`Console`] to assign a sequence number.
pub fn entry_from_console_api_called(
    params: &Value,
) -> Option<(LogLevel, String, Option<SourceLocation>)> {
    let level_str = params.get("type").and_then(|v| v.as_str()).unwrap_or("log");
    let level = LogLevel::from_cdp(level_str);

    let args = params.get("args").and_then(|v| v.as_array());
    let message = match args {
        Some(arr) if !arr.is_empty() => arr
            .iter()
            .map(format_remote_object)
            .collect::<Vec<_>>()
            .join(" "),
        _ => String::new(),
    };

    let location = params.get("stackTrace").and_then(|st| {
        st.get("callFrames")
            .and_then(|cf| cf.as_array())
            .and_then(|arr| arr.first())
            .and_then(|frame| {
                let url = frame.get("url")?.as_str()?.to_string();
                let line = frame.get("lineNumber")?.as_u64()? as u32;
                let column = frame.get("columnNumber")?.as_u64().unwrap_or(0) as u32;
                Some(SourceLocation { url, line, column })
            })
    });

    Some((level, message, location))
}

/// Bounded console log buffer.
#[derive(Debug, Clone)]
pub struct Console {
    entries: Vec<LogEntry>,
    capacity: usize,
    next_seq: u64,
}

impl Console {
    /// Create a console with the default 5000-entry capacity.
    pub fn new() -> Self {
        Self::with_capacity(5000)
    }

    /// Create a console with an explicit capacity.
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            entries: Vec::with_capacity(capacity.min(1024)),
            capacity: capacity.max(1),
            next_seq: 0,
        }
    }

    /// Push a new entry. Returns the assigned sequence number.
    ///
    /// Evicts the oldest entry if at capacity.
    pub fn push(
        &mut self,
        level: LogLevel,
        message: impl Into<String>,
        location: Option<SourceLocation>,
    ) -> u64 {
        let seq = self.next_seq;
        self.next_seq += 1;
        let entry = LogEntry {
            seq,
            level,
            message: message.into(),
            location,
        };
        if self.entries.len() >= self.capacity {
            self.entries.remove(0);
        }
        self.entries.push(entry);
        seq
    }

    /// Borrow the entries currently in the buffer, oldest first.
    pub fn entries(&self) -> &[LogEntry] {
        &self.entries
    }

    /// Iterate over the entries that survive `filter`, oldest first.
    /// Borrows live with the [`Console`], so the caller can render
    /// without cloning. Use [`Console::entries`] when no filter is
    /// active to avoid the indirection.
    pub fn iter_filtered(&self, filter: LevelFilter) -> impl Iterator<Item = &LogEntry> + '_ {
        self.entries
            .iter()
            .filter(move |e| filter.includes(e.level))
    }

    /// Filter then collapse adjacent identical entries. Two entries are
    /// considered the same when both `level` and `message` match
    /// exactly. Returns `(representative_entry, count)` pairs in
    /// chronological order with `count >= 1`. The representative is
    /// the *first* entry of the run -- its `seq` and `location` carry
    /// forward, which is what the UI wants to render and click.
    ///
    /// Non-adjacent duplicates are deliberately NOT merged. A log
    /// reappearing later belongs on its own row -- collapsing across
    /// gaps would hide the fact that the loop body fired again after
    /// something else ran in between.
    pub fn coalesced_filtered(&self, filter: LevelFilter) -> Vec<(&LogEntry, usize)> {
        let mut out: Vec<(&LogEntry, usize)> = Vec::new();
        for e in self.iter_filtered(filter) {
            if let Some(last) = out.last_mut() {
                if last.0.level == e.level && last.0.message == e.message {
                    last.1 += 1;
                    continue;
                }
            }
            out.push((e, 1));
        }
        out
    }

    /// Count of entries that survive `filter`. Used by the pane header
    /// to render "7/123 entries" without materialising a Vec.
    pub fn count_filtered(&self, filter: LevelFilter) -> usize {
        self.iter_filtered(filter).count()
    }

    /// Number of entries currently held.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// True when there are no entries.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Drop all entries. Sequence counter is preserved so the UI can detect
    /// the discontinuity if it cares.
    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

impl Default for Console {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn level_from_cdp() {
        assert_eq!(LogLevel::from_cdp("log"), LogLevel::Log);
        assert_eq!(LogLevel::from_cdp("info"), LogLevel::Info);
        assert_eq!(LogLevel::from_cdp("warning"), LogLevel::Warn);
        assert_eq!(LogLevel::from_cdp("warn"), LogLevel::Warn);
        assert_eq!(LogLevel::from_cdp("error"), LogLevel::Error);
        assert_eq!(LogLevel::from_cdp("debug"), LogLevel::Debug);
        assert_eq!(LogLevel::from_cdp("trace"), LogLevel::Trace);
        assert_eq!(LogLevel::from_cdp("nonsense"), LogLevel::Log);
    }

    #[test]
    fn format_string_arg() {
        let v = serde_json::json!({"type": "string", "value": "hello"});
        assert_eq!(format_remote_object(&v), "hello");
    }

    #[test]
    fn format_number_arg() {
        let v = serde_json::json!({"type": "number", "value": 42});
        assert_eq!(format_remote_object(&v), "42");
    }

    #[test]
    fn format_object_arg_uses_description() {
        let v = serde_json::json!({"type": "object", "description": "Array(3)"});
        assert_eq!(format_remote_object(&v), "Array(3)");
    }

    #[test]
    fn format_unknown_arg() {
        let v = serde_json::json!({});
        assert_eq!(format_remote_object(&v), "<unknown>");
    }

    #[test]
    fn entry_from_full_payload() {
        let params = serde_json::json!({
            "type": "warn",
            "args": [
                {"type": "string", "value": "deprecated:"},
                {"type": "string", "value": "use foo() instead"}
            ],
            "stackTrace": {
                "callFrames": [{
                    "url": "app.bundle.js",
                    "lineNumber": 100,
                    "columnNumber": 5
                }]
            }
        });
        let (level, msg, loc) = entry_from_console_api_called(&params).unwrap();
        assert_eq!(level, LogLevel::Warn);
        assert_eq!(msg, "deprecated: use foo() instead");
        let loc = loc.unwrap();
        assert_eq!(loc.url, "app.bundle.js");
        assert_eq!(loc.line, 100);
        assert_eq!(loc.column, 5);
    }

    #[test]
    fn entry_without_stack_trace() {
        let params = serde_json::json!({
            "type": "log",
            "args": [{"type": "string", "value": "hi"}]
        });
        let (_, msg, loc) = entry_from_console_api_called(&params).unwrap();
        assert_eq!(msg, "hi");
        assert!(loc.is_none());
    }

    #[test]
    fn console_assigns_unique_seqs() {
        let mut c = Console::new();
        let a = c.push(LogLevel::Log, "first", None);
        let b = c.push(LogLevel::Log, "second", None);
        assert_eq!(a, 0);
        assert_eq!(b, 1);
        assert_ne!(a, b);
    }

    #[test]
    fn console_evicts_at_capacity() {
        let mut c = Console::with_capacity(2);
        c.push(LogLevel::Log, "a", None);
        c.push(LogLevel::Log, "b", None);
        c.push(LogLevel::Log, "c", None);
        assert_eq!(c.len(), 2);
        // Oldest ("a") evicted; "b" and "c" remain.
        assert_eq!(c.entries()[0].message, "b");
        assert_eq!(c.entries()[1].message, "c");
        // Seq numbers preserved on the survivors.
        assert_eq!(c.entries()[0].seq, 1);
        assert_eq!(c.entries()[1].seq, 2);
    }

    #[test]
    fn console_clear_preserves_seq_counter() {
        let mut c = Console::new();
        c.push(LogLevel::Log, "x", None);
        c.clear();
        let next = c.push(LogLevel::Log, "y", None);
        assert_eq!(next, 1);
    }

    #[test]
    fn level_tags_distinct() {
        let tags = [
            LogLevel::Log,
            LogLevel::Info,
            LogLevel::Warn,
            LogLevel::Error,
            LogLevel::Debug,
            LogLevel::Trace,
        ]
        .iter()
        .map(|l| l.tag())
        .collect::<Vec<_>>();
        let mut sorted = tags.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), tags.len());
    }

    fn seeded_console() -> Console {
        let mut c = Console::with_capacity(100);
        c.push(LogLevel::Log, "l1", None);
        c.push(LogLevel::Info, "i1", None);
        c.push(LogLevel::Warn, "w1", None);
        c.push(LogLevel::Error, "e1", None);
        c.push(LogLevel::Debug, "d1", None);
        c.push(LogLevel::Trace, "t1", None);
        c
    }

    #[test]
    fn level_filter_all_includes_every_level() {
        for l in [
            LogLevel::Log,
            LogLevel::Info,
            LogLevel::Warn,
            LogLevel::Error,
            LogLevel::Debug,
            LogLevel::Trace,
        ] {
            assert!(LevelFilter::All.includes(l));
        }
    }

    #[test]
    fn level_filter_errors_only_includes_just_error() {
        assert!(LevelFilter::ErrorsOnly.includes(LogLevel::Error));
        for l in [
            LogLevel::Log,
            LogLevel::Info,
            LogLevel::Warn,
            LogLevel::Debug,
            LogLevel::Trace,
        ] {
            assert!(!LevelFilter::ErrorsOnly.includes(l));
        }
    }

    #[test]
    fn level_filter_errors_and_warnings_skips_the_quiet_levels() {
        assert!(LevelFilter::ErrorsAndWarnings.includes(LogLevel::Error));
        assert!(LevelFilter::ErrorsAndWarnings.includes(LogLevel::Warn));
        for l in [
            LogLevel::Log,
            LogLevel::Info,
            LogLevel::Debug,
            LogLevel::Trace,
        ] {
            assert!(!LevelFilter::ErrorsAndWarnings.includes(l));
        }
    }

    #[test]
    fn iter_filtered_all_yields_every_entry() {
        let c = seeded_console();
        let collected: Vec<_> = c.iter_filtered(LevelFilter::All).map(|e| e.level).collect();
        assert_eq!(collected.len(), 6);
    }

    #[test]
    fn iter_filtered_errors_only_picks_one() {
        let c = seeded_console();
        let collected: Vec<_> = c
            .iter_filtered(LevelFilter::ErrorsOnly)
            .map(|e| e.message.clone())
            .collect();
        assert_eq!(collected, vec!["e1"]);
        assert_eq!(c.count_filtered(LevelFilter::ErrorsOnly), 1);
    }

    #[test]
    fn iter_filtered_errors_and_warnings_picks_two_in_order() {
        let c = seeded_console();
        // Preserve insertion order: warning came before error in the seed.
        let collected: Vec<_> = c
            .iter_filtered(LevelFilter::ErrorsAndWarnings)
            .map(|e| e.message.clone())
            .collect();
        assert_eq!(collected, vec!["w1", "e1"]);
        assert_eq!(c.count_filtered(LevelFilter::ErrorsAndWarnings), 2);
    }

    #[test]
    fn default_level_filter_is_all() {
        // Catches an accidental change of the Default impl that would
        // silently start hiding entries from new consoles.
        assert_eq!(LevelFilter::default(), LevelFilter::All);
    }

    #[test]
    fn coalesced_empty_console_returns_nothing() {
        let c = Console::new();
        assert!(c.coalesced_filtered(LevelFilter::All).is_empty());
    }

    #[test]
    fn coalesced_singletons_pass_through_one_to_one() {
        // All-distinct messages -- coalescing should be a no-op apart
        // from wrapping each entry in `(entry, 1)`.
        let mut c = Console::with_capacity(10);
        c.push(LogLevel::Log, "a", None);
        c.push(LogLevel::Warn, "b", None);
        c.push(LogLevel::Error, "c", None);
        let out = c.coalesced_filtered(LevelFilter::All);
        assert_eq!(out.len(), 3);
        for (_, count) in &out {
            assert_eq!(*count, 1);
        }
    }

    #[test]
    fn coalesced_collapses_adjacent_identical_runs() {
        let mut c = Console::with_capacity(10);
        c.push(LogLevel::Log, "tick", None);
        c.push(LogLevel::Log, "tick", None);
        c.push(LogLevel::Log, "tick", None);
        c.push(LogLevel::Warn, "ratelimit", None);
        c.push(LogLevel::Warn, "ratelimit", None);
        c.push(LogLevel::Log, "tick", None); // non-adjacent to first run
        let out = c.coalesced_filtered(LevelFilter::All);
        let counts: Vec<_> = out.iter().map(|(e, n)| (e.message.clone(), *n)).collect();
        assert_eq!(
            counts,
            vec![
                ("tick".to_string(), 3),
                ("ratelimit".to_string(), 2),
                ("tick".to_string(), 1),
            ]
        );
    }

    #[test]
    fn coalesced_different_levels_with_same_message_do_not_merge() {
        // A warning and a log with identical bodies are different
        // signal -- don't collapse them, even when adjacent.
        let mut c = Console::with_capacity(10);
        c.push(LogLevel::Log, "boom", None);
        c.push(LogLevel::Warn, "boom", None);
        let out = c.coalesced_filtered(LevelFilter::All);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].0.level, LogLevel::Log);
        assert_eq!(out[1].0.level, LogLevel::Warn);
    }

    #[test]
    fn coalesced_representative_is_the_first_entry_of_the_run() {
        // seq + location of the representative should be the first
        // entry in the run -- that's the seq/location the UI clicks.
        let mut c = Console::with_capacity(10);
        let first_seq = c.push(LogLevel::Log, "x", None);
        c.push(LogLevel::Log, "x", None);
        c.push(LogLevel::Log, "x", None);
        let out = c.coalesced_filtered(LevelFilter::All);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].0.seq, first_seq);
        assert_eq!(out[0].1, 3);
    }

    #[test]
    fn coalesced_honours_level_filter_before_collapsing() {
        // Layer order matters: filter first, then coalesce. Errors
        // separated by logs in the source buffer should collapse into
        // a single row once the level filter removes the logs.
        let mut c = Console::with_capacity(10);
        c.push(LogLevel::Error, "fail", None);
        c.push(LogLevel::Log, "intervening", None);
        c.push(LogLevel::Error, "fail", None);
        c.push(LogLevel::Error, "fail", None);
        let out = c.coalesced_filtered(LevelFilter::ErrorsOnly);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].1, 3);
    }
}
