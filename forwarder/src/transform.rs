use std::borrow::Cow;
use std::fmt;
use std::sync::OnceLock;

use serde::de::{self, MapAccess, SeqAccess, Visitor};
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Stable emission order for per-layer attributes, matching the
/// `AKARI_LAYER_*` order in the extension's `profiler.h`.
const LAYER_SPECS: [(&str, &str, &str); 10] = [
    (
        "app",
        "akari.layer.app.duration_ms",
        "akari.layer.app.count",
    ),
    ("db", "akari.layer.db.duration_ms", "akari.layer.db.count"),
    (
        "cache",
        "akari.layer.cache.duration_ms",
        "akari.layer.cache.count",
    ),
    (
        "http",
        "akari.layer.http.duration_ms",
        "akari.layer.http.count",
    ),
    (
        "template",
        "akari.layer.template.duration_ms",
        "akari.layer.template.count",
    ),
    (
        "messaging",
        "akari.layer.messaging.duration_ms",
        "akari.layer.messaging.count",
    ),
    (
        "search",
        "akari.layer.search.duration_ms",
        "akari.layer.search.count",
    ),
    (
        "compile",
        "akari.layer.compile.duration_ms",
        "akari.layer.compile.count",
    ),
    ("gc", "akari.layer.gc.duration_ms", "akari.layer.gc.count"),
    ("io", "akari.layer.io.duration_ms", "akari.layer.io.count"),
];

fn layer_index(name: &str) -> Option<usize> {
    match name {
        "app" => Some(0),
        "db" => Some(1),
        "cache" => Some(2),
        "http" => Some(3),
        "template" => Some(4),
        "messaging" => Some(5),
        "search" => Some(6),
        "compile" => Some(7),
        "gc" => Some(8),
        "io" => Some(9),
        _ => None,
    }
}

/// Stack-allocated per-layer time breakdown matching `map[string][]uint64` on
/// the wire (`layer_name -> [duration_ns, count]`).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct LayerSummary {
    entries: [Option<(u64, u64)>; LAYER_SPECS.len()],
}

impl LayerSummary {
    pub fn insert(&mut self, name: &str, duration_ns: u64, count: u64) {
        if let Some(idx) = layer_index(name) {
            self.entries[idx] = Some((duration_ns, count));
        }
    }

    pub fn is_empty(&self) -> bool {
        self.entries.iter().all(Option::is_none)
    }
}

impl Serialize for LayerSummary {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let len = self.entries.iter().filter(|e| e.is_some()).count();
        let mut map = serializer.serialize_map(Some(len))?;
        for (idx, entry) in self.entries.iter().enumerate() {
            if let Some((duration_ns, count)) = entry {
                map.serialize_entry(LAYER_SPECS[idx].0, &[*duration_ns, *count])?;
            }
        }
        map.end()
    }
}

struct LayerPair(Option<(u64, u64)>);

impl<'de> Deserialize<'de> for LayerPair {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct PairVisitor;

        impl<'de> Visitor<'de> for PairVisitor {
            type Value = LayerPair;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a sequence of [duration_ns, count]")
            }

            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(LayerPair(None))
            }

            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(LayerPair(None))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let first: Option<u64> = seq.next_element()?;
                let second: Option<u64> = seq.next_element()?;
                while seq.next_element::<de::IgnoredAny>()?.is_some() {}
                match (first, second) {
                    (Some(dur), Some(cnt)) => Ok(LayerPair(Some((dur, cnt)))),
                    _ => Ok(LayerPair(None)),
                }
            }
        }

        deserializer.deserialize_any(PairVisitor)
    }
}

impl<'de> Deserialize<'de> for LayerSummary {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct LayerSummaryVisitor;

        impl<'de> Visitor<'de> for LayerSummaryVisitor {
            type Value = LayerSummary;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a map of layer name to [duration_ns, count]")
            }

            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(LayerSummary::default())
            }

            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(LayerSummary::default())
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut summary = LayerSummary::default();
                while let Some(key) = map.next_key::<Cow<'de, str>>()? {
                    if let Some(idx) = layer_index(&key) {
                        let pair: LayerPair = map.next_value()?;
                        if let Some(val) = pair.0 {
                            summary.entries[idx] = Some(val);
                        }
                    } else {
                        let _: de::IgnoredAny = map.next_value()?;
                    }
                }
                Ok(summary)
            }
        }

        deserializer.deserialize_any(LayerSummaryVisitor)
    }
}

/// Deserializes msgpack `bin` (zero-copy when possible), `str`, byte sequence,
/// or `nil` into `Cow<'de, [u8]>`, and serializes as msgpack `bin`.
mod opt_bytes {
    use super::*;

    pub fn serialize<S: Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_bytes(bytes)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Cow<'de, [u8]>, D::Error> {
        struct BytesVisitor;

        impl<'de> Visitor<'de> for BytesVisitor {
            type Value = Cow<'de, [u8]>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("bytes, string, sequence of u8, or nil")
            }

            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(Cow::Borrowed(&[]))
            }

            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(Cow::Borrowed(&[]))
            }

            fn visit_borrowed_bytes<E: de::Error>(self, v: &'de [u8]) -> Result<Self::Value, E> {
                Ok(Cow::Borrowed(v))
            }

            fn visit_bytes<E: de::Error>(self, v: &[u8]) -> Result<Self::Value, E> {
                Ok(Cow::Owned(v.to_vec()))
            }

            fn visit_byte_buf<E: de::Error>(self, v: Vec<u8>) -> Result<Self::Value, E> {
                Ok(Cow::Owned(v))
            }

            fn visit_borrowed_str<E: de::Error>(self, v: &'de str) -> Result<Self::Value, E> {
                Ok(Cow::Borrowed(v.as_bytes()))
            }

            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(Cow::Owned(v.as_bytes().to_vec()))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut out = Vec::with_capacity(seq.size_hint().unwrap_or(0));
                while let Some(b) = seq.next_element::<u8>()? {
                    out.push(b);
                }
                Ok(Cow::Owned(out))
            }
        }

        deserializer.deserialize_any(BytesVisitor)
    }
}

fn null_to_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

fn is_empty_bytes(b: &[u8]) -> bool {
    b.is_empty()
}

fn is_empty_str(s: &str) -> bool {
    s.is_empty()
}

fn is_zero_u8(v: &u8) -> bool {
    *v == 0
}

fn is_zero_u32(v: &u32) -> bool {
    *v == 0
}

fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}

fn is_zero_i64(v: &i64) -> bool {
    *v == 0
}

/// Wire format sent by the PHP extension over UDP. A datagram carries either
/// spans (from `udp_export_spans`) or log records (from `udp_export_logs`),
/// never both — but the type tolerates either being present.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct Datagram<'a> {
    #[serde(rename = "v", default)]
    pub version: u8,
    #[serde(rename = "sn", default, borrow)]
    pub service_name: Cow<'a, str>,
    #[serde(rename = "ti", default, borrow, with = "opt_bytes")]
    pub trace_id: Cow<'a, [u8]>,
    #[serde(
        rename = "sp",
        default,
        borrow,
        deserialize_with = "null_to_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub spans: Vec<Span<'a>>,
    #[serde(
        rename = "lg",
        default,
        borrow,
        deserialize_with = "null_to_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub logs: Vec<LogRecord<'a>>,
}

/// Single context key/value (always string-valued from PHP).
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogAttr<'a> {
    #[serde(rename = "k", default, borrow)]
    pub key: Cow<'a, str>,
    #[serde(rename = "v", default, borrow)]
    pub value: Cow<'a, str>,
}

/// Mirrors the C `profiler_log_record_t` msgpack encoding.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct LogRecord<'a> {
    #[serde(rename = "tn", default)]
    pub time_ns: u64,
    #[serde(rename = "sv", default, borrow)]
    pub severity_text: Cow<'a, str>,
    #[serde(rename = "bo", default, borrow)]
    pub body: Cow<'a, str>,
    #[serde(
        rename = "tr",
        default,
        borrow,
        with = "opt_bytes",
        skip_serializing_if = "is_empty_bytes"
    )]
    pub trace_id: Cow<'a, [u8]>,
    #[serde(
        rename = "sp",
        default,
        borrow,
        with = "opt_bytes",
        skip_serializing_if = "is_empty_bytes"
    )]
    pub span_id: Cow<'a, [u8]>,
    #[serde(
        rename = "at",
        default,
        borrow,
        deserialize_with = "null_to_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub attributes: Vec<LogAttr<'a>>,
}

/// Represents a single span in the msgpack datagram.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct Span<'a> {
    #[serde(rename = "s", default, borrow, with = "opt_bytes")]
    pub span_id: Cow<'a, [u8]>,
    #[serde(
        rename = "p",
        default,
        borrow,
        with = "opt_bytes",
        skip_serializing_if = "is_empty_bytes"
    )]
    pub parent_span_id: Cow<'a, [u8]>,
    #[serde(rename = "n", default, borrow)]
    pub name: Cow<'a, str>,
    #[serde(rename = "k", default)]
    pub kind: u8,
    #[serde(rename = "sc", default)]
    pub status_code: u8,
    #[serde(rename = "sm", default, borrow)]
    pub status_msg: Cow<'a, str>,
    #[serde(rename = "ts", default)]
    pub start_ns: u64,
    #[serde(rename = "te", default)]
    pub end_ns: u64,
    #[serde(rename = "fn", default, borrow)]
    pub function: Cow<'a, str>,
    #[serde(rename = "fp", default, borrow)]
    pub filepath: Cow<'a, str>,
    #[serde(rename = "ns", default, borrow)]
    pub namespace: Cow<'a, str>,
    #[serde(rename = "ln", default)]
    pub lineno: u32,

    // HTTP attrs (shared by root SERVER span and curl CLIENT span)
    #[serde(rename = "hm", default, borrow, skip_serializing_if = "is_empty_str")]
    pub http_method: Cow<'a, str>,
    #[serde(rename = "up", default, borrow, skip_serializing_if = "is_empty_str")]
    pub url_path: Cow<'a, str>,
    #[serde(rename = "us", default, borrow, skip_serializing_if = "is_empty_str")]
    pub url_scheme: Cow<'a, str>,
    #[serde(rename = "sa", default, borrow, skip_serializing_if = "is_empty_str")]
    pub server_addr: Cow<'a, str>,
    #[serde(rename = "pt", default, skip_serializing_if = "is_zero_i64")]
    pub server_port: i64,
    #[serde(rename = "hc", default, skip_serializing_if = "is_zero_i64")]
    pub status_http: i64,
    #[serde(rename = "hu", default, borrow, skip_serializing_if = "is_empty_str")]
    pub http_url: Cow<'a, str>,
    #[serde(rename = "ha", default, borrow, skip_serializing_if = "is_empty_str")]
    pub http_addr: Cow<'a, str>,
    #[serde(rename = "hp", default, skip_serializing_if = "is_zero_i64")]
    pub http_port: i64,

    // Database attrs (PDO/SQLite/MySQLi/Redis/etc. spans, kind=3 CLIENT)
    #[serde(rename = "ds", default, borrow, skip_serializing_if = "is_empty_str")]
    pub db_system: Cow<'a, str>,
    #[serde(rename = "dn", default, borrow, skip_serializing_if = "is_empty_str")]
    pub db_name: Cow<'a, str>,
    #[serde(rename = "du", default, borrow, skip_serializing_if = "is_empty_str")]
    pub db_user: Cow<'a, str>,
    #[serde(rename = "dq", default, borrow, skip_serializing_if = "is_empty_str")]
    pub db_statement: Cow<'a, str>,

    // Messaging attrs (AMQP spans)
    #[serde(rename = "ms", default, borrow, skip_serializing_if = "is_empty_str")]
    pub msg_system: Cow<'a, str>,
    #[serde(rename = "mo", default, borrow, skip_serializing_if = "is_empty_str")]
    pub msg_operation: Cow<'a, str>,
    #[serde(rename = "md", default, borrow, skip_serializing_if = "is_empty_str")]
    pub msg_dest: Cow<'a, str>,
    #[serde(
        rename = "lt",
        default,
        borrow,
        with = "opt_bytes",
        skip_serializing_if = "is_empty_bytes"
    )]
    pub linked_trace_id: Cow<'a, [u8]>,
    #[serde(
        rename = "ls",
        default,
        borrow,
        with = "opt_bytes",
        skip_serializing_if = "is_empty_bytes"
    )]
    pub linked_span_id: Cow<'a, [u8]>,

    // Template attrs (Twig spans)
    #[serde(rename = "tg", default, borrow, skip_serializing_if = "is_empty_str")]
    pub template_engine: Cow<'a, str>,
    #[serde(rename = "tn", default, borrow, skip_serializing_if = "is_empty_str")]
    pub template_name: Cow<'a, str>,
    #[serde(rename = "tb", default, borrow, skip_serializing_if = "is_empty_str")]
    pub template_block: Cow<'a, str>,

    // Exception event (child spans)
    #[serde(rename = "et", default, borrow, skip_serializing_if = "is_empty_str")]
    pub exception_type: Cow<'a, str>,
    #[serde(rename = "em", default, borrow, skip_serializing_if = "is_empty_str")]
    pub exception_message: Cow<'a, str>,
    #[serde(rename = "ev", default, skip_serializing_if = "is_zero_u64")]
    pub exception_time_ns: u64,

    // Userland tags/custom variables attached by the PHP API.
    #[serde(
        rename = "ct",
        default,
        borrow,
        deserialize_with = "null_to_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub custom_tags: Vec<LogAttr<'a>>,

    // Root span: PHP runtime environment
    #[serde(rename = "pv", default, borrow, skip_serializing_if = "is_empty_str")]
    pub php_version: Cow<'a, str>,
    #[serde(rename = "ps", default, borrow, skip_serializing_if = "is_empty_str")]
    pub php_sapi: Cow<'a, str>,
    #[serde(rename = "oc", default, skip_serializing_if = "is_zero_u8")]
    pub opcache_on: u8,
    #[serde(rename = "om", default, skip_serializing_if = "is_zero_u32")]
    pub opcache_mem_mb: u32,
    #[serde(rename = "mt", default, skip_serializing_if = "is_zero_u32")]
    pub max_exec_time: u32,
    #[serde(rename = "ml", default, skip_serializing_if = "is_zero_u32")]
    pub memory_limit_mb: u32,
    #[serde(rename = "pm", default, skip_serializing_if = "is_zero_u64")]
    pub peak_mem_bytes: u64,
    #[serde(rename = "de", default, skip_serializing_if = "is_zero_u8")]
    pub display_errors: u8,

    // Root span: framework-detected route/controller
    #[serde(rename = "hr", default, borrow, skip_serializing_if = "is_empty_str")]
    pub http_route: Cow<'a, str>,
    #[serde(rename = "hk", default, borrow, skip_serializing_if = "is_empty_str")]
    pub http_controller: Cow<'a, str>,

    // Root span: full CLI command line (process.command_line)
    #[serde(rename = "pc", default, borrow, skip_serializing_if = "is_empty_str")]
    pub process_command_line: Cow<'a, str>,

    // Root span: head-sampling decision (1 = full child-span tree collected,
    // 0 = "keep-frame" — only root + layer summary).
    #[serde(rename = "sd", default, skip_serializing_if = "is_zero_u8")]
    pub sampled: u8,

    // Root span: per-layer time breakdown.
    #[serde(rename = "ly", default, skip_serializing_if = "LayerSummary::is_empty")]
    pub layers: LayerSummary,
}

// ── OTLP JSON serialization types ──

struct UintStr(u64);

impl Serialize for UintStr {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut buf = itoa::Buffer::new();
        serializer.serialize_str(buf.format(self.0))
    }
}

struct IntStr(i64);

impl Serialize for IntStr {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut buf = itoa::Buffer::new();
        serializer.serialize_str(buf.format(self.0))
    }
}

#[derive(Serialize)]
struct OtlpExportRequest<'a> {
    #[serde(rename = "resourceSpans")]
    resource_spans: [OtlpResourceSpan<'a>; 1],
}

#[derive(Serialize)]
struct OtlpResourceSpan<'a> {
    resource: OtlpResource<'a>,
    #[serde(rename = "scopeSpans")]
    scope_spans: [OtlpScopeSpan<'a>; 1],
}

#[derive(Serialize)]
struct OtlpResource<'a> {
    attributes: &'a [OtlpKeyValue<'a>],
}

#[derive(Serialize)]
struct OtlpScopeSpan<'a> {
    scope: OtlpScope,
    spans: Vec<OtlpSpan<'a>>,
}

#[derive(Serialize)]
struct OtlpScope {
    name: &'static str,
    version: &'static str,
}

#[derive(Serialize)]
struct OtlpSpanLink<'a> {
    #[serde(rename = "traceId")]
    trace_id: Cow<'a, str>,
    #[serde(rename = "spanId")]
    span_id: Cow<'a, str>,
}

#[derive(Serialize)]
struct OtlpSpan<'a> {
    #[serde(rename = "traceId")]
    trace_id: &'a str,
    #[serde(rename = "spanId")]
    span_id: Cow<'a, str>,
    #[serde(rename = "parentSpanId", skip_serializing_if = "Option::is_none")]
    parent_span_id: Option<Cow<'a, str>>,
    name: &'a str,
    kind: u8,
    #[serde(rename = "startTimeUnixNano")]
    start_time_ns: UintStr,
    #[serde(rename = "endTimeUnixNano")]
    end_time_ns: UintStr,
    attributes: Vec<OtlpKeyValue<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    links: Option<[OtlpSpanLink<'a>; 1]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    events: Option<[OtlpSpanEvent<'a>; 1]>,
    status: OtlpStatus<'a>,
}

#[derive(Serialize)]
struct OtlpSpanEvent<'a> {
    name: &'static str,
    #[serde(rename = "timeUnixNano")]
    time_unix_ns: UintStr,
    attributes: Vec<OtlpKeyValue<'a>>,
}

#[derive(Serialize)]
struct OtlpStatus<'a> {
    code: u8,
    #[serde(skip_serializing_if = "str::is_empty")]
    message: &'a str,
}

#[derive(Serialize)]
struct OtlpKeyValue<'a> {
    key: &'a str,
    value: OtlpAnyValue<'a>,
}

#[derive(Serialize)]
enum OtlpAnyValue<'a> {
    #[serde(rename = "stringValue")]
    String(&'a str),
    #[serde(rename = "intValue")]
    Uint(UintStr),
    #[serde(rename = "intValue")]
    Int(IntStr),
    #[serde(rename = "doubleValue")]
    Double(f64),
}

#[derive(Serialize)]
struct OtlpLogsRequest<'a> {
    #[serde(rename = "resourceLogs")]
    resource_logs: [OtlpResourceLogs<'a>; 1],
}

#[derive(Serialize)]
struct OtlpResourceLogs<'a> {
    resource: OtlpResource<'a>,
    #[serde(rename = "scopeLogs")]
    scope_logs: [OtlpScopeLog<'a>; 1],
}

#[derive(Serialize)]
struct OtlpScopeLog<'a> {
    scope: OtlpScope,
    #[serde(rename = "logRecords")]
    log_records: Vec<OtlpLogRecord<'a>>,
}

#[derive(Serialize)]
struct OtlpLogRecord<'a> {
    #[serde(rename = "timeUnixNano")]
    time_unix_nano: UintStr,
    #[serde(rename = "severityNumber")]
    severity_number: i32,
    #[serde(rename = "severityText", skip_serializing_if = "str::is_empty")]
    severity_text: &'a str,
    body: OtlpAnyValue<'a>,
    #[serde(rename = "traceId", skip_serializing_if = "Option::is_none")]
    trace_id: Option<Cow<'a, str>>,
    #[serde(rename = "spanId", skip_serializing_if = "Option::is_none")]
    span_id: Option<Cow<'a, str>>,
    attributes: Vec<OtlpKeyValue<'a>>,
}

/// Holds the OTLP JSON bodies produced from one datagram. Each is `None` when
/// the datagram carried no records of that signal, so the caller only POSTs
/// the endpoints that have data.
#[derive(Debug, Default)]
pub struct TransformResult {
    pub traces: Option<Vec<u8>>,
    pub logs: Option<Vec<u8>>,
}

#[derive(Debug)]
pub enum TransformError {
    MsgpackDecode(rmp_serde::decode::Error),
    UnsupportedVersion(u8),
    JsonEncode(serde_json::Error),
}

impl fmt::Display for TransformError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TransformError::MsgpackDecode(err) => write!(f, "msgpack decode: {err}"),
            TransformError::UnsupportedVersion(v) => write!(f, "unsupported protocol version: {v}"),
            TransformError::JsonEncode(err) => write!(f, "json encode: {err}"),
        }
    }
}

impl std::error::Error for TransformError {}

/// Maps a PSR-3 / common severity text onto the OTLP `SeverityNumber` buckets
/// (`TRACE=1`, `DEBUG=5`, `INFO=9`, `WARN=13`, `ERROR=17`, `FATAL=21`).
/// Unknown text defaults to `INFO`.
pub fn severity_number(text: &str) -> i32 {
    let trimmed = text.trim();
    if trimmed.eq_ignore_ascii_case("trace") {
        1
    } else if trimmed.eq_ignore_ascii_case("debug") {
        5
    } else if trimmed.eq_ignore_ascii_case("info") || trimmed.eq_ignore_ascii_case("notice") {
        9
    } else if trimmed.eq_ignore_ascii_case("warn") || trimmed.eq_ignore_ascii_case("warning") {
        13
    } else if trimmed.eq_ignore_ascii_case("error")
        || trimmed.eq_ignore_ascii_case("err")
        || trimmed.eq_ignore_ascii_case("critical")
        || trimmed.eq_ignore_ascii_case("crit")
        || trimmed.eq_ignore_ascii_case("alert")
    {
        17
    } else if trimmed.eq_ignore_ascii_case("fatal")
        || trimmed.eq_ignore_ascii_case("emergency")
        || trimmed.eq_ignore_ascii_case("emerg")
    {
        21
    } else {
        9
    }
}

/// Checks if a byte slice is all null bytes (`0x00`) or all ASCII `'0'` chars.
#[inline]
fn is_zero_id(b: &[u8]) -> bool {
    let mut all_null = true;
    let mut all_ascii_zero = true;
    for &c in b {
        if c != 0 {
            all_null = false;
        }
        if c != b'0' {
            all_ascii_zero = false;
        }
        if !all_null && !all_ascii_zero {
            return false;
        }
    }
    all_null || all_ascii_zero
}

#[inline]
fn bytes_to_str<'a>(b: &'a [u8]) -> Cow<'a, str> {
    String::from_utf8_lossy(b)
}

fn cached_hostname() -> &'static str {
    static HOSTNAME: OnceLock<String> = OnceLock::new();
    HOSTNAME
        .get_or_init(|| gethostname::gethostname().to_string_lossy().into_owned())
        .as_str()
}

const fn cached_os() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "darwin"
    }
    #[cfg(not(target_os = "macos"))]
    {
        std::env::consts::OS
    }
}

fn build_resource_attrs<'a>(service_name: &'a str) -> Vec<OtlpKeyValue<'a>> {
    let mut attrs = Vec::with_capacity(6);
    attrs.push(OtlpKeyValue {
        key: "service.name",
        value: OtlpAnyValue::String(service_name),
    });
    attrs.push(OtlpKeyValue {
        key: "telemetry.sdk.name",
        value: OtlpAnyValue::String("opentelemetry"),
    });
    attrs.push(OtlpKeyValue {
        key: "telemetry.sdk.language",
        value: OtlpAnyValue::String("php"),
    });
    attrs.push(OtlpKeyValue {
        key: "telemetry.sdk.version",
        value: OtlpAnyValue::String("0.1.0"),
    });
    let host = cached_hostname();
    if !host.is_empty() {
        attrs.push(OtlpKeyValue {
            key: "host.name",
            value: OtlpAnyValue::String(host),
        });
    }
    let os = cached_os();
    if !os.is_empty() {
        attrs.push(OtlpKeyValue {
            key: "os.type",
            value: OtlpAnyValue::String(os),
        });
    }
    attrs
}

/// Decodes a msgpack datagram into OTLP JSON bodies (traces and/or logs).
pub fn transform(data: &[u8]) -> Result<TransformResult, TransformError> {
    let dg: Datagram<'_> = rmp_serde::from_slice(data).map_err(TransformError::MsgpackDecode)?;

    if dg.version != 1 {
        return Err(TransformError::UnsupportedVersion(dg.version));
    }

    let trace_id = bytes_to_str(dg.trace_id.as_ref());
    let res_attrs = build_resource_attrs(dg.service_name.as_ref());

    let mut result = TransformResult::default();

    if !dg.logs.is_empty() {
        result.logs = Some(build_logs_request(&dg.logs, &res_attrs)?);
    }

    if dg.spans.is_empty() {
        return Ok(result);
    }

    let mut otlp_spans = Vec::with_capacity(dg.spans.len());
    for s in &dg.spans {
        let parent_span_id = {
            let pid = s.parent_span_id.as_ref();
            if pid.len() == 16 && !is_zero_id(pid) {
                Some(bytes_to_str(pid))
            } else {
                None
            }
        };

        let mut attrs = Vec::with_capacity(12);

        if !s.function.is_empty() {
            attrs.push(OtlpKeyValue {
                key: "code.function",
                value: OtlpAnyValue::String(s.function.as_ref()),
            });
        }
        if !s.namespace.is_empty() {
            attrs.push(OtlpKeyValue {
                key: "code.namespace",
                value: OtlpAnyValue::String(s.namespace.as_ref()),
            });
        }
        if !s.filepath.is_empty() {
            attrs.push(OtlpKeyValue {
                key: "code.filepath",
                value: OtlpAnyValue::String(s.filepath.as_ref()),
            });
        }
        if s.lineno > 0 {
            attrs.push(OtlpKeyValue {
                key: "code.lineno",
                value: OtlpAnyValue::Uint(UintStr(u64::from(s.lineno))),
            });
        }

        // Database attrs for CLIENT spans
        if !s.db_system.is_empty() {
            attrs.push(OtlpKeyValue {
                key: "db.system",
                value: OtlpAnyValue::String(s.db_system.as_ref()),
            });
        }
        if !s.db_name.is_empty() {
            attrs.push(OtlpKeyValue {
                key: "db.name",
                value: OtlpAnyValue::String(s.db_name.as_ref()),
            });
        }
        if !s.db_user.is_empty() {
            attrs.push(OtlpKeyValue {
                key: "db.user",
                value: OtlpAnyValue::String(s.db_user.as_ref()),
            });
        }
        if !s.db_statement.is_empty() {
            attrs.push(OtlpKeyValue {
                key: "db.statement",
                value: OtlpAnyValue::String(s.db_statement.as_ref()),
            });
        }

        // HTTP client attrs (curl spans, kind=3)
        if !s.http_url.is_empty() {
            attrs.push(OtlpKeyValue {
                key: "url.full",
                value: OtlpAnyValue::String(s.http_url.as_ref()),
            });
        }
        if !s.http_method.is_empty() && s.kind == 3 {
            attrs.push(OtlpKeyValue {
                key: "http.request.method",
                value: OtlpAnyValue::String(s.http_method.as_ref()),
            });
        }
        if !s.http_addr.is_empty() && s.kind == 3 {
            attrs.push(OtlpKeyValue {
                key: "server.address",
                value: OtlpAnyValue::String(s.http_addr.as_ref()),
            });
        }
        if s.http_port > 0 && s.kind == 3 {
            attrs.push(OtlpKeyValue {
                key: "server.port",
                value: OtlpAnyValue::Int(IntStr(s.http_port)),
            });
        }
        if s.status_http > 0 && s.kind == 3 {
            attrs.push(OtlpKeyValue {
                key: "http.response.status_code",
                value: OtlpAnyValue::Int(IntStr(s.status_http)),
            });
        }

        // Messaging attrs (AMQP spans)
        if !s.msg_system.is_empty() {
            attrs.push(OtlpKeyValue {
                key: "messaging.system",
                value: OtlpAnyValue::String(s.msg_system.as_ref()),
            });
        }
        if !s.msg_operation.is_empty() {
            attrs.push(OtlpKeyValue {
                key: "messaging.operation.name",
                value: OtlpAnyValue::String(s.msg_operation.as_ref()),
            });
        }
        if !s.msg_dest.is_empty() {
            attrs.push(OtlpKeyValue {
                key: "messaging.destination.name",
                value: OtlpAnyValue::String(s.msg_dest.as_ref()),
            });
        }

        // Template attrs (Twig spans)
        if !s.template_engine.is_empty() {
            attrs.push(OtlpKeyValue {
                key: "template.engine",
                value: OtlpAnyValue::String(s.template_engine.as_ref()),
            });
        }
        if !s.template_name.is_empty() {
            attrs.push(OtlpKeyValue {
                key: "template.name",
                value: OtlpAnyValue::String(s.template_name.as_ref()),
            });
        }
        if !s.template_block.is_empty() {
            attrs.push(OtlpKeyValue {
                key: "template.block_name",
                value: OtlpAnyValue::String(s.template_block.as_ref()),
            });
        }

        // Span links (consumer -> producer trace context)
        let links = if s.linked_trace_id.len() == 32 && s.linked_span_id.len() == 16 {
            Some([OtlpSpanLink {
                trace_id: bytes_to_str(s.linked_trace_id.as_ref()),
                span_id: bytes_to_str(s.linked_span_id.as_ref()),
            }])
        } else {
            None
        };

        // Exception event
        let events = if !s.exception_type.is_empty() {
            let mut event_attrs = Vec::with_capacity(2);
            event_attrs.push(OtlpKeyValue {
                key: "exception.type",
                value: OtlpAnyValue::String(s.exception_type.as_ref()),
            });
            if !s.exception_message.is_empty() {
                event_attrs.push(OtlpKeyValue {
                    key: "exception.message",
                    value: OtlpAnyValue::String(s.exception_message.as_ref()),
                });
            }
            Some([OtlpSpanEvent {
                name: "exception",
                time_unix_ns: UintStr(s.exception_time_ns),
                attributes: event_attrs,
            }])
        } else {
            None
        };

        for tag in &s.custom_tags {
            if tag.key.is_empty() {
                continue;
            }
            attrs.push(OtlpKeyValue {
                key: tag.key.as_ref(),
                value: OtlpAnyValue::String(tag.value.as_ref()),
            });
        }

        // Root-span attributes (HTTP for SERVER roots, command line for CLI roots,
        // plus shared runtime annotations). A SERVER span is always the root; a CLI
        // root is INTERNAL but is the only INTERNAL span carrying php.sapi. HTTP
        // fields stay individually guarded so they don't appear on a CLI root.
        if s.kind == 2 || !s.php_sapi.is_empty() {
            if !s.http_method.is_empty() {
                attrs.push(OtlpKeyValue {
                    key: "http.request.method",
                    value: OtlpAnyValue::String(s.http_method.as_ref()),
                });
            }
            if !s.url_path.is_empty() {
                attrs.push(OtlpKeyValue {
                    key: "url.path",
                    value: OtlpAnyValue::String(s.url_path.as_ref()),
                });
            }
            if !s.url_scheme.is_empty() {
                attrs.push(OtlpKeyValue {
                    key: "url.scheme",
                    value: OtlpAnyValue::String(s.url_scheme.as_ref()),
                });
            }
            if !s.server_addr.is_empty() {
                attrs.push(OtlpKeyValue {
                    key: "server.address",
                    value: OtlpAnyValue::String(s.server_addr.as_ref()),
                });
            }
            if s.server_port > 0 {
                attrs.push(OtlpKeyValue {
                    key: "server.port",
                    value: OtlpAnyValue::Int(IntStr(s.server_port)),
                });
            }
            if s.status_http > 0 {
                attrs.push(OtlpKeyValue {
                    key: "http.response.status_code",
                    value: OtlpAnyValue::Int(IntStr(s.status_http)),
                });
            }
            // Framework-detected route and controller
            if !s.http_route.is_empty() {
                attrs.push(OtlpKeyValue {
                    key: "http.route",
                    value: OtlpAnyValue::String(s.http_route.as_ref()),
                });
            }
            if !s.http_controller.is_empty() {
                attrs.push(OtlpKeyValue {
                    key: "http.controller",
                    value: OtlpAnyValue::String(s.http_controller.as_ref()),
                });
            }
            if !s.process_command_line.is_empty() {
                attrs.push(OtlpKeyValue {
                    key: "process.command_line",
                    value: OtlpAnyValue::String(s.process_command_line.as_ref()),
                });
            }
            // PHP runtime environment annotations
            if !s.php_version.is_empty() {
                attrs.push(OtlpKeyValue {
                    key: "php.version",
                    value: OtlpAnyValue::String(s.php_version.as_ref()),
                });
            }
            if !s.php_sapi.is_empty() {
                attrs.push(OtlpKeyValue {
                    key: "php.sapi",
                    value: OtlpAnyValue::String(s.php_sapi.as_ref()),
                });
            }
            attrs.push(OtlpKeyValue {
                key: "php.opcache.enabled",
                value: OtlpAnyValue::Uint(UintStr(u64::from(s.opcache_on))),
            });
            if s.opcache_on == 1 {
                attrs.push(OtlpKeyValue {
                    key: "php.opcache.memory_consumption_mb",
                    value: OtlpAnyValue::Uint(UintStr(u64::from(s.opcache_mem_mb))),
                });
            }
            if s.max_exec_time > 0 {
                attrs.push(OtlpKeyValue {
                    key: "php.max_execution_time",
                    value: OtlpAnyValue::Uint(UintStr(u64::from(s.max_exec_time))),
                });
            }
            if s.memory_limit_mb > 0 {
                attrs.push(OtlpKeyValue {
                    key: "php.memory_limit_mb",
                    value: OtlpAnyValue::Uint(UintStr(u64::from(s.memory_limit_mb))),
                });
            }
            if s.peak_mem_bytes > 0 {
                attrs.push(OtlpKeyValue {
                    key: "php.memory.peak_usage_bytes",
                    value: OtlpAnyValue::Uint(UintStr(s.peak_mem_bytes)),
                });
            }
            attrs.push(OtlpKeyValue {
                key: "php.display_errors",
                value: OtlpAnyValue::Uint(UintStr(u64::from(s.display_errors))),
            });

            // Head-sampling decision.
            attrs.push(OtlpKeyValue {
                key: "akari.sampled",
                value: OtlpAnyValue::Uint(UintStr(u64::from(s.sampled))),
            });

            // Per-layer time breakdown in stable layer order.
            for (idx, entry) in s.layers.entries.iter().enumerate() {
                let Some((duration_ns, count)) = entry else {
                    continue;
                };
                attrs.push(OtlpKeyValue {
                    key: LAYER_SPECS[idx].1,
                    value: OtlpAnyValue::Double(*duration_ns as f64 / 1e6),
                });
                attrs.push(OtlpKeyValue {
                    key: LAYER_SPECS[idx].2,
                    value: OtlpAnyValue::Uint(UintStr(*count)),
                });
            }
        }

        otlp_spans.push(OtlpSpan {
            trace_id: trace_id.as_ref(),
            span_id: bytes_to_str(s.span_id.as_ref()),
            parent_span_id,
            name: s.name.as_ref(),
            kind: s.kind,
            start_time_ns: UintStr(s.start_ns),
            end_time_ns: UintStr(s.end_ns),
            attributes: attrs,
            links,
            events,
            status: OtlpStatus {
                code: s.status_code,
                message: s.status_msg.as_ref(),
            },
        });
    }

    let req = OtlpExportRequest {
        resource_spans: [OtlpResourceSpan {
            resource: OtlpResource {
                attributes: &res_attrs,
            },
            scope_spans: [OtlpScopeSpan {
                scope: OtlpScope {
                    name: "akari",
                    version: "0.1.0",
                },
                spans: otlp_spans,
            }],
        }],
    };

    let traces_json = serde_json::to_vec(&req).map_err(TransformError::JsonEncode)?;
    result.traces = Some(traces_json);
    Ok(result)
}

fn build_logs_request<'a>(
    logs: &'a [LogRecord<'a>],
    res_attrs: &'a [OtlpKeyValue<'a>],
) -> Result<Vec<u8>, TransformError> {
    let mut records = Vec::with_capacity(logs.len());
    for lr in logs {
        let trace_id = {
            let tid = lr.trace_id.as_ref();
            if tid.len() == 32 && !is_zero_id(tid) {
                Some(bytes_to_str(tid))
            } else {
                None
            }
        };
        let span_id = {
            let sid = lr.span_id.as_ref();
            if sid.len() == 16 && !is_zero_id(sid) {
                Some(bytes_to_str(sid))
            } else {
                None
            }
        };
        let attrs = lr
            .attributes
            .iter()
            .map(|a| OtlpKeyValue {
                key: a.key.as_ref(),
                value: OtlpAnyValue::String(a.value.as_ref()),
            })
            .collect();

        records.push(OtlpLogRecord {
            time_unix_nano: UintStr(lr.time_ns),
            severity_number: severity_number(lr.severity_text.as_ref()),
            severity_text: lr.severity_text.as_ref(),
            body: OtlpAnyValue::String(lr.body.as_ref()),
            trace_id,
            span_id,
            attributes: attrs,
        });
    }

    let req = OtlpLogsRequest {
        resource_logs: [OtlpResourceLogs {
            resource: OtlpResource {
                attributes: res_attrs,
            },
            scope_logs: [OtlpScopeLog {
                scope: OtlpScope {
                    name: "akari",
                    version: "0.1.0",
                },
                log_records: records,
            }],
        }],
    };

    serde_json::to_vec(&req).map_err(TransformError::JsonEncode)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    const TRACE_ID: &[u8] = b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const SPAN_ID: &[u8] = b"bbbbbbbbbbbbbbbb";

    fn make_datagram<'a>(service_name: &'a str, spans: Vec<Span<'a>>) -> Datagram<'a> {
        Datagram {
            version: 1,
            service_name: Cow::Borrowed(service_name),
            trace_id: Cow::Borrowed(TRACE_ID),
            spans,
            logs: Vec::new(),
        }
    }

    fn find_attr(traces_json: &[u8], key: &str) -> Option<Value> {
        let v: Value = serde_json::from_slice(traces_json).expect("invalid JSON");
        for rs in v["resourceSpans"].as_array()? {
            for ss in rs["scopeSpans"].as_array()? {
                for sp in ss["spans"].as_array()? {
                    if let Some(attrs) = sp["attributes"].as_array() {
                        for a in attrs {
                            if a["key"] == key {
                                return Some(a["value"].clone());
                            }
                        }
                    }
                }
            }
        }
        None
    }

    #[test]
    fn basic_span() {
        let dg = make_datagram(
            "test-svc",
            vec![Span {
                span_id: Cow::Borrowed(SPAN_ID),
                parent_span_id: Cow::Borrowed(SPAN_ID),
                name: Cow::Borrowed("GET /index"),
                kind: 2,
                status_code: 0,
                start_ns: 1000,
                end_ns: 2000,
                ..Default::default()
            }],
        );

        let data = rmp_serde::to_vec_named(&dg).unwrap();
        let res = transform(&data).unwrap();
        let traces = res.traces.expect("expected traces");
        assert!(res.logs.is_none());

        let v: Value = serde_json::from_slice(&traces).unwrap();
        let rs = &v["resourceSpans"][0];
        let svc_attr = &rs["resource"]["attributes"][0];
        assert_eq!(svc_attr["key"], "service.name");
        assert_eq!(svc_attr["value"]["stringValue"], "test-svc");

        let spans = rs["scopeSpans"][0]["spans"].as_array().unwrap();
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0]["parentSpanId"], "bbbbbbbbbbbbbbbb");
    }

    #[test]
    fn zero_parent_span_id_omitted() {
        for zero_pid in [vec![0u8; 16], vec![b'0'; 16]] {
            let dg = make_datagram(
                "test-svc",
                vec![Span {
                    span_id: Cow::Borrowed(SPAN_ID),
                    parent_span_id: Cow::Owned(zero_pid),
                    name: Cow::Borrowed("GET /"),
                    kind: 2,
                    start_ns: 1,
                    end_ns: 2,
                    ..Default::default()
                }],
            );
            let data = rmp_serde::to_vec_named(&dg).unwrap();
            let res = transform(&data).unwrap();
            let v: Value = serde_json::from_slice(res.traces.as_ref().unwrap()).unwrap();
            assert!(
                v["resourceSpans"][0]["scopeSpans"][0]["spans"][0]
                    .get("parentSpanId")
                    .is_none()
            );
        }
    }

    #[test]
    fn layer_summary_and_sampled() {
        let mut layers = LayerSummary::default();
        layers.insert("app", 1_500_000, 0);
        layers.insert("db", 500_000, 3);

        let dg = make_datagram(
            "test-svc",
            vec![Span {
                span_id: Cow::Borrowed(SPAN_ID),
                name: Cow::Borrowed("GET /index"),
                kind: 2,
                start_ns: 1000,
                end_ns: 2000,
                sampled: 1,
                layers,
                ..Default::default()
            }],
        );
        let data = rmp_serde::to_vec_named(&dg).unwrap();
        let res = transform(&data).unwrap();
        let traces = res.traces.unwrap();

        assert_eq!(
            find_attr(&traces, "akari.sampled").unwrap()["intValue"],
            "1"
        );
        assert_eq!(
            find_attr(&traces, "akari.layer.db.duration_ms").unwrap()["doubleValue"],
            0.5
        );
        assert_eq!(
            find_attr(&traces, "akari.layer.db.count").unwrap()["intValue"],
            "3"
        );
        assert_eq!(
            find_attr(&traces, "akari.layer.app.duration_ms").unwrap()["doubleValue"],
            1.5
        );
        assert!(find_attr(&traces, "akari.layer.redis.duration_ms").is_none());
    }

    #[test]
    fn custom_tags() {
        let dg = make_datagram(
            "test-svc",
            vec![Span {
                span_id: Cow::Borrowed(SPAN_ID),
                name: Cow::Borrowed("GET /checkout"),
                kind: 2,
                start_ns: 1000,
                end_ns: 2000,
                custom_tags: vec![
                    LogAttr {
                        key: Cow::Borrowed("customer.id"),
                        value: Cow::Borrowed("42"),
                    },
                    LogAttr {
                        key: Cow::Borrowed("custom.tenant"),
                        value: Cow::Borrowed("acme"),
                    },
                ],
                ..Default::default()
            }],
        );
        let data = rmp_serde::to_vec_named(&dg).unwrap();
        let res = transform(&data).unwrap();
        let traces = res.traces.unwrap();

        assert_eq!(
            find_attr(&traces, "customer.id").unwrap()["stringValue"],
            "42"
        );
        assert_eq!(
            find_attr(&traces, "custom.tenant").unwrap()["stringValue"],
            "acme"
        );
    }

    #[test]
    fn exception_event() {
        let dg = make_datagram(
            "test-svc",
            vec![Span {
                span_id: Cow::Borrowed(SPAN_ID),
                name: Cow::Borrowed("PDO::execute"),
                kind: 3,
                start_ns: 1000,
                end_ns: 2000,
                exception_type: Cow::Borrowed("PDOException"),
                exception_message: Cow::Borrowed("SQLSTATE[42S02]"),
                exception_time_ns: 1500,
                ..Default::default()
            }],
        );
        let data = rmp_serde::to_vec_named(&dg).unwrap();
        let res = transform(&data).unwrap();
        let v: Value = serde_json::from_slice(&res.traces.unwrap()).unwrap();
        let events = v["resourceSpans"][0]["scopeSpans"][0]["spans"][0]["events"]
            .as_array()
            .unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["name"], "exception");
        assert_eq!(events[0]["timeUnixNano"], "1500");

        let attrs = events[0]["attributes"].as_array().unwrap();
        assert!(
            attrs.iter().any(
                |a| a["key"] == "exception.type" && a["value"]["stringValue"] == "PDOException"
            )
        );
        assert!(attrs.iter().any(|a| {
            a["key"] == "exception.message" && a["value"]["stringValue"] == "SQLSTATE[42S02]"
        }));
    }

    #[test]
    fn root_span_runtime_env() {
        let dg = make_datagram(
            "test-svc",
            vec![Span {
                span_id: Cow::Borrowed(SPAN_ID),
                name: Cow::Borrowed("GET /index"),
                kind: 2,
                start_ns: 1000,
                end_ns: 2000,
                php_version: Cow::Borrowed("8.5.6"),
                php_sapi: Cow::Borrowed("fpm-fcgi"),
                opcache_on: 1,
                opcache_mem_mb: 128,
                max_exec_time: 60,
                memory_limit_mb: 512,
                peak_mem_bytes: 10485760,
                display_errors: 0,
                ..Default::default()
            }],
        );
        let data = rmp_serde::to_vec_named(&dg).unwrap();
        let res = transform(&data).unwrap();
        let raw = String::from_utf8(res.traces.unwrap()).unwrap();

        for check in [
            "php.version",
            "8.5.6",
            "php.sapi",
            "fpm-fcgi",
            "php.opcache.enabled",
            "php.opcache.memory_consumption_mb",
            "128",
            "php.max_execution_time",
            "php.memory_limit_mb",
            "php.memory.peak_usage_bytes",
            "10485760",
            "php.display_errors",
        ] {
            assert!(raw.contains(check), "missing {check:?} in output");
        }
    }

    #[test]
    fn root_span_cli_command_line() {
        let dg = make_datagram(
            "test-svc",
            vec![Span {
                span_id: Cow::Borrowed(SPAN_ID),
                name: Cow::Borrowed("php bin/console asset:install"),
                kind: 1,
                start_ns: 1000,
                end_ns: 2000,
                php_version: Cow::Borrowed("8.5.6"),
                php_sapi: Cow::Borrowed("cli"),
                process_command_line: Cow::Borrowed("bin/console asset:install --no-debug"),
                ..Default::default()
            }],
        );
        let data = rmp_serde::to_vec_named(&dg).unwrap();
        let res = transform(&data).unwrap();
        let raw = String::from_utf8(res.traces.unwrap()).unwrap();

        for check in [
            "process.command_line",
            "bin/console asset:install --no-debug",
            "php.sapi",
            "cli",
        ] {
            assert!(raw.contains(check), "missing {check:?} in output");
        }
    }

    #[test]
    fn root_span_framework() {
        let dg = make_datagram(
            "test-svc",
            vec![Span {
                span_id: Cow::Borrowed(SPAN_ID),
                name: Cow::Borrowed(r"GET App\Controller\BlogController::index"),
                kind: 2,
                start_ns: 1000,
                end_ns: 2000,
                http_route: Cow::Borrowed("app_blog_index"),
                http_controller: Cow::Borrowed(r"App\Controller\BlogController::index"),
                ..Default::default()
            }],
        );
        let data = rmp_serde::to_vec_named(&dg).unwrap();
        let res = transform(&data).unwrap();
        let raw = String::from_utf8(res.traces.unwrap()).unwrap();

        for check in [
            "http.route",
            "app_blog_index",
            "http.controller",
            r"App\\Controller\\BlogController::index",
        ] {
            assert!(raw.contains(check), "missing {check:?} in output");
        }
    }

    #[test]
    fn client_messaging_and_template_attrs() {
        let dg = make_datagram(
            "test-svc",
            vec![Span {
                span_id: Cow::Borrowed(SPAN_ID),
                name: Cow::Borrowed("curl_exec"),
                kind: 3,
                start_ns: 10,
                end_ns: 20,
                http_url: Cow::Borrowed("https://api.example.com/items"),
                http_method: Cow::Borrowed("POST"),
                http_addr: Cow::Borrowed("api.example.com"),
                http_port: 443,
                status_http: 201,
                msg_system: Cow::Borrowed("rabbitmq"),
                msg_operation: Cow::Borrowed("process"),
                msg_dest: Cow::Borrowed("orders"),
                linked_trace_id: Cow::Borrowed(TRACE_ID),
                linked_span_id: Cow::Borrowed(SPAN_ID),
                template_engine: Cow::Borrowed("twig"),
                template_name: Cow::Borrowed("home.html.twig"),
                template_block: Cow::Borrowed("body"),
                ..Default::default()
            }],
        );
        let data = rmp_serde::to_vec_named(&dg).unwrap();
        let res = transform(&data).unwrap();
        let traces = res.traces.unwrap();

        assert_eq!(
            find_attr(&traces, "url.full").unwrap()["stringValue"],
            "https://api.example.com/items"
        );
        assert_eq!(
            find_attr(&traces, "http.request.method").unwrap()["stringValue"],
            "POST"
        );
        assert_eq!(
            find_attr(&traces, "server.address").unwrap()["stringValue"],
            "api.example.com"
        );
        assert_eq!(
            find_attr(&traces, "server.port").unwrap()["intValue"],
            "443"
        );
        assert_eq!(
            find_attr(&traces, "http.response.status_code").unwrap()["intValue"],
            "201"
        );
        assert_eq!(
            find_attr(&traces, "messaging.system").unwrap()["stringValue"],
            "rabbitmq"
        );
        assert_eq!(
            find_attr(&traces, "template.block_name").unwrap()["stringValue"],
            "body"
        );

        let v: Value = serde_json::from_slice(&traces).unwrap();
        let links = v["resourceSpans"][0]["scopeSpans"][0]["spans"][0]["links"]
            .as_array()
            .unwrap();
        assert_eq!(links.len(), 1);
        assert_eq!(links[0]["traceId"], "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
        assert_eq!(links[0]["spanId"], "bbbbbbbbbbbbbbbb");
    }

    #[test]
    fn msgpack_roundtrip() {
        let original = Span {
            span_id: Cow::Borrowed(SPAN_ID),
            name: Cow::Borrowed("test"),
            exception_type: Cow::Borrowed("Error"),
            exception_message: Cow::Borrowed("oops"),
            exception_time_ns: 999,
            php_version: Cow::Borrowed("8.5.6"),
            php_sapi: Cow::Borrowed("cli"),
            http_route: Cow::Borrowed("home"),
            http_controller: Cow::Borrowed("HomeController"),
            process_command_line: Cow::Borrowed("bin/console cache:clear"),
            opcache_on: 1,
            opcache_mem_mb: 256,
            max_exec_time: 30,
            memory_limit_mb: 1024,
            peak_mem_bytes: 65536,
            display_errors: 1,
            ..Default::default()
        };

        let data = rmp_serde::to_vec_named(&original).unwrap();
        let decoded: Span<'_> = rmp_serde::from_slice(&data).unwrap();

        assert_eq!(decoded.exception_type, "Error");
        assert_eq!(decoded.exception_message, "oops");
        assert_eq!(decoded.exception_time_ns, 999);
        assert_eq!(decoded.php_version, "8.5.6");
        assert_eq!(decoded.http_route, "home");
        assert_eq!(decoded.http_controller, "HomeController");
        assert_eq!(decoded.process_command_line, "bin/console cache:clear");
    }

    #[test]
    fn logs_transform() {
        let dg = Datagram {
            version: 1,
            service_name: Cow::Borrowed("svc"),
            trace_id: Cow::Borrowed(TRACE_ID),
            spans: Vec::new(),
            logs: vec![LogRecord {
                time_ns: 1500,
                severity_text: Cow::Borrowed("warning"),
                body: Cow::Borrowed("hello"),
                trace_id: Cow::Borrowed(TRACE_ID),
                span_id: Cow::Borrowed(SPAN_ID),
                attributes: vec![LogAttr {
                    key: Cow::Borrowed("user_id"),
                    value: Cow::Borrowed("42"),
                }],
            }],
        };

        let data = rmp_serde::to_vec_named(&dg).unwrap();
        let res = transform(&data).unwrap();
        assert!(res.traces.is_none());
        let logs = res.logs.expect("expected logs body");

        let v: Value = serde_json::from_slice(&logs).unwrap();
        let rl = &v["resourceLogs"][0];
        assert_eq!(
            rl["resource"]["attributes"][0]["value"]["stringValue"],
            "svc"
        );

        let recs = rl["scopeLogs"][0]["logRecords"].as_array().unwrap();
        assert_eq!(recs.len(), 1);
        let rec = &recs[0];
        assert_eq!(rec["severityNumber"], 13);
        assert_eq!(rec["severityText"], "warning");
        assert_eq!(rec["body"]["stringValue"], "hello");
        assert_eq!(rec["traceId"], "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
        assert_eq!(rec["spanId"], "bbbbbbbbbbbbbbbb");
        assert_eq!(rec["attributes"][0]["key"], "user_id");
        assert_eq!(rec["attributes"][0]["value"]["stringValue"], "42");
    }

    #[test]
    fn severity_mapping() {
        let cases = [
            ("trace", 1),
            ("debug", 5),
            ("info", 9),
            ("notice", 9),
            ("warning", 13),
            ("warn", 13),
            ("error", 17),
            ("critical", 17),
            ("alert", 17),
            ("fatal", 21),
            ("emergency", 21),
            ("unknown", 9),
            ("WARNING", 13),
            ("  Info  ", 9),
        ];
        for (text, want) in cases {
            assert_eq!(severity_number(text), want, "severity_number({text:?})");
        }
    }

    #[test]
    fn logs_and_spans_separate() {
        let spans_dg = make_datagram(
            "svc",
            vec![Span {
                span_id: Cow::Borrowed(SPAN_ID),
                name: Cow::Borrowed("x"),
                kind: 1,
                start_ns: 1,
                end_ns: 2,
                ..Default::default()
            }],
        );
        let data = rmp_serde::to_vec_named(&spans_dg).unwrap();
        let res = transform(&data).unwrap();
        assert!(res.traces.is_some() && res.logs.is_none());

        let logs_dg = Datagram {
            version: 1,
            service_name: Cow::Borrowed("svc"),
            trace_id: Cow::Borrowed(TRACE_ID),
            spans: Vec::new(),
            logs: vec![LogRecord {
                time_ns: 1,
                severity_text: Cow::Borrowed("info"),
                body: Cow::Borrowed("x"),
                ..Default::default()
            }],
        };
        let data = rmp_serde::to_vec_named(&logs_dg).unwrap();
        let res = transform(&data).unwrap();
        assert!(res.logs.is_some() && res.traces.is_none());
    }

    #[test]
    fn log_record_roundtrip() {
        let original = LogRecord {
            time_ns: 999,
            severity_text: Cow::Borrowed("error"),
            body: Cow::Borrowed("boom"),
            trace_id: Cow::Borrowed(TRACE_ID),
            span_id: Cow::Borrowed(SPAN_ID),
            attributes: vec![LogAttr {
                key: Cow::Borrowed("k"),
                value: Cow::Borrowed("v"),
            }],
        };
        let data = rmp_serde::to_vec_named(&original).unwrap();
        let decoded: LogRecord<'_> = rmp_serde::from_slice(&data).unwrap();

        assert_eq!(decoded.severity_text, "error");
        assert_eq!(decoded.body, "boom");
        assert_eq!(decoded.time_ns, 999);
        assert_eq!(decoded.attributes.len(), 1);
        assert_eq!(decoded.attributes[0].key, "k");
        assert_eq!(decoded.attributes[0].value, "v");
    }

    #[test]
    fn rejects_unsupported_version() {
        let dg = Datagram {
            version: 2,
            service_name: Cow::Borrowed("svc"),
            trace_id: Cow::Borrowed(TRACE_ID),
            spans: Vec::new(),
            logs: Vec::new(),
        };
        let data = rmp_serde::to_vec_named(&dg).unwrap();
        let err = transform(&data).unwrap_err();
        assert!(matches!(err, TransformError::UnsupportedVersion(2)));
    }
}
