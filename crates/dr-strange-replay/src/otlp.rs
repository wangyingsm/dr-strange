//! OTLP/HTTP export requests — logs and traces, JSON or protobuf — read into
//! plain records the agents' adapters take apart.
//!
//! Only the fields a model call is rebuilt from are read: names, times, ids,
//! attributes, a log's body, a span's events. OTLP/JSON differs from the proto
//! mapping in two ways the specification states: trace and span ids are hex,
//! not base64, and enums are integers. 64-bit integers may be strings or
//! numbers. An attribute's value becomes JSON: bytes as lowercase hex, an array
//! as an array, a key-value list as an object. Unknown fields are ignored.

use serde_json::{Map, Value};

use crate::error::{Error, Result};

/// How a request body is encoded, by its `content-type`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encoding {
    /// `application/json`.
    Json,
    /// `application/x-protobuf`.
    Protobuf,
}

impl Encoding {
    /// The encoding a `content-type` names, parameters ignored.
    pub fn of(content_type: &str) -> Option<Self> {
        let essence = content_type.split(';').next()?.trim();
        match essence.to_ascii_lowercase().as_str() {
            "application/json" => Some(Encoding::Json),
            "application/x-protobuf" | "application/protobuf" => Some(Encoding::Protobuf),
            _ => None,
        }
    }
}

/// Which signal an export carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    /// `/v1/logs`.
    Logs,
    /// `/v1/traces`.
    Traces,
}

/// The body an export is answered with: empty when all was taken, else a
/// `partial_success` naming how many records were rejected and why.
pub fn export_response(encoding: Encoding, signal: Signal, rejected: i64, why: &str) -> Vec<u8> {
    match encoding {
        Encoding::Json => {
            if rejected == 0 && why.is_empty() {
                return b"{}".to_vec();
            }
            let count = match signal {
                Signal::Logs => "rejectedLogRecords",
                Signal::Traces => "rejectedSpans",
            };
            let mut partial = Map::new();
            partial.insert(count.into(), Value::from(rejected));
            partial.insert("errorMessage".into(), Value::from(why));
            serde_json::json!({ "partialSuccess": partial })
                .to_string()
                .into_bytes()
        }
        Encoding::Protobuf => proto::export_response(rejected, why),
    }
}

/// Attributes by key.
pub type Attributes = Map<String, Value>;

/// Where a record came from: its resource's attributes and its scope's name.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Origin {
    /// The resource's attributes (`service.name`, …).
    pub resource: Attributes,
    /// The instrumentation scope's name.
    pub scope: String,
}

/// One log record.
#[derive(Debug, Clone, PartialEq)]
pub struct Log {
    /// The event's name: `event_name`, else the `event.name` attribute, else empty.
    pub name: String,
    /// When it happened, in unix milliseconds: its time, else when it was observed.
    pub at_ms: i64,
    /// Its body, null when it has none.
    pub body: Value,
    /// Its attributes.
    pub attributes: Attributes,
    /// Its resource and scope.
    pub origin: Origin,
    /// The trace it belongs to, hex; empty when none.
    pub trace_id: String,
}

/// One span event.
#[derive(Debug, Clone, PartialEq)]
pub struct SpanEvent {
    /// Its name.
    pub name: String,
    /// When it happened, in unix milliseconds.
    pub at_ms: i64,
    /// Its attributes.
    pub attributes: Attributes,
}

/// One span.
#[derive(Debug, Clone, PartialEq)]
pub struct Span {
    /// Its name.
    pub name: String,
    /// Its trace, hex.
    pub trace_id: String,
    /// Its own id, hex.
    pub span_id: String,
    /// Its parent's id, hex; empty for a root.
    pub parent_id: String,
    /// When it started and ended, in unix milliseconds.
    pub start_ms: i64,
    /// When it ended.
    pub end_ms: i64,
    /// Its attributes.
    pub attributes: Attributes,
    /// Its events, in order.
    pub events: Vec<SpanEvent>,
    /// Its resource and scope.
    pub origin: Origin,
}

/// The log records of an export request.
pub fn logs(body: &[u8], encoding: Encoding) -> Result<Vec<Log>> {
    match encoding {
        Encoding::Json => json::logs(&parse(body)?),
        Encoding::Protobuf => proto::logs(body),
    }
}

/// The spans of an export request.
pub fn spans(body: &[u8], encoding: Encoding) -> Result<Vec<Span>> {
    match encoding {
        Encoding::Json => json::spans(&parse(body)?),
        Encoding::Protobuf => proto::spans(body),
    }
}

fn parse(body: &[u8]) -> Result<Value> {
    serde_json::from_slice(body).map_err(|e| malformed(&format!("not JSON: {e}")))
}

fn malformed(what: &str) -> Error {
    Error::Malformed {
        format: "OTLP",
        what: what.to_string(),
    }
}

fn ms(nanos: u64) -> i64 {
    i64::try_from(nanos / 1_000_000).unwrap_or(i64::MAX)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A log's name: `event_name`, else its `event.name` attribute.
fn log_name(event_name: String, attributes: &Attributes) -> String {
    if event_name.is_empty() {
        attributes
            .get("event.name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    } else {
        event_name
    }
}

mod json {
    use super::*;

    fn list<'v>(v: &'v Value, key: &str) -> impl Iterator<Item = &'v Value> {
        v.get(key).and_then(Value::as_array).into_iter().flatten()
    }

    fn string(v: &Value, key: &str) -> String {
        v.get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    }

    /// A 64-bit integer written as a number or a string.
    fn int(v: Option<&Value>) -> Option<i64> {
        match v? {
            Value::Number(n) => n.as_i64().or_else(|| n.as_u64().map(|u| u as i64)),
            Value::String(s) => s.parse().ok(),
            _ => None,
        }
    }

    fn nanos_ms(v: &Value, key: &str) -> i64 {
        int(v.get(key)).map_or(0, |n| ms(n.max(0) as u64))
    }

    fn value(v: &Value) -> Value {
        if let Some(s) = v.get("stringValue") {
            return s.clone();
        }
        if let Some(b) = v.get("boolValue") {
            return b.clone();
        }
        if let Some(i) = int(v.get("intValue")) {
            return Value::from(i);
        }
        if let Some(d) = v.get("doubleValue") {
            return d.clone();
        }
        if let Some(a) = v.get("arrayValue") {
            return Value::Array(list(a, "values").map(value).collect());
        }
        if let Some(kv) = v.get("kvlistValue") {
            return Value::Object(attributes(kv, "values"));
        }
        if let Some(b) = v.get("bytesValue").and_then(Value::as_str) {
            return Value::String(hex(&base64(b)));
        }
        Value::Null
    }

    fn attributes(v: &Value, key: &str) -> Attributes {
        list(v, key)
            .map(|kv| {
                (
                    string(kv, "key"),
                    kv.get("value").map_or(Value::Null, value),
                )
            })
            .collect()
    }

    fn origin(resource: &Value, scope: &Value) -> Origin {
        Origin {
            resource: resource
                .get("resource")
                .map(|r| attributes(r, "attributes"))
                .unwrap_or_default(),
            scope: scope
                .get("scope")
                .map(|s| string(s, "name"))
                .unwrap_or_default(),
        }
    }

    pub(super) fn logs(v: &Value) -> Result<Vec<Log>> {
        let Some(resources) = v.get("resourceLogs").and_then(Value::as_array) else {
            return Err(malformed("a logs export has no `resourceLogs`"));
        };
        let mut out = Vec::new();
        for r in resources {
            for s in list(r, "scopeLogs") {
                for l in list(s, "logRecords") {
                    let attributes = attributes(l, "attributes");
                    let at = match nanos_ms(l, "timeUnixNano") {
                        0 => nanos_ms(l, "observedTimeUnixNano"),
                        at => at,
                    };
                    out.push(Log {
                        name: log_name(string(l, "eventName"), &attributes),
                        at_ms: at,
                        body: l.get("body").map_or(Value::Null, value),
                        attributes,
                        origin: origin(r, s),
                        trace_id: string(l, "traceId").to_ascii_lowercase(),
                    });
                }
            }
        }
        Ok(out)
    }

    pub(super) fn spans(v: &Value) -> Result<Vec<Span>> {
        let Some(resources) = v.get("resourceSpans").and_then(Value::as_array) else {
            return Err(malformed("a traces export has no `resourceSpans`"));
        };
        let mut out = Vec::new();
        for r in resources {
            for s in list(r, "scopeSpans") {
                for span in list(s, "spans") {
                    out.push(Span {
                        name: string(span, "name"),
                        trace_id: string(span, "traceId").to_ascii_lowercase(),
                        span_id: string(span, "spanId").to_ascii_lowercase(),
                        parent_id: string(span, "parentSpanId").to_ascii_lowercase(),
                        start_ms: nanos_ms(span, "startTimeUnixNano"),
                        end_ms: nanos_ms(span, "endTimeUnixNano"),
                        attributes: attributes(span, "attributes"),
                        events: list(span, "events")
                            .map(|e| SpanEvent {
                                name: string(e, "name"),
                                at_ms: nanos_ms(e, "timeUnixNano"),
                                attributes: attributes(e, "attributes"),
                            })
                            .collect(),
                        origin: origin(r, s),
                    });
                }
            }
        }
        Ok(out)
    }

    /// Standard base64, padding optional; a character outside it ends the input.
    fn base64(text: &str) -> Vec<u8> {
        let mut out = Vec::new();
        let (mut acc, mut bits) = (0u32, 0u32);
        for c in text.bytes() {
            let v = match c {
                b'A'..=b'Z' => c - b'A',
                b'a'..=b'z' => c - b'a' + 26,
                b'0'..=b'9' => c - b'0' + 52,
                b'+' | b'-' => 62,
                b'/' | b'_' => 63,
                _ => break,
            };
            acc = (acc << 6) | u32::from(v);
            bits += 6;
            if bits >= 8 {
                bits -= 8;
                out.push((acc >> bits) as u8);
            }
        }
        out
    }
}

/// The OTLP messages read, with the proto's own field numbers.
mod proto {
    use prost::Message;

    use super::*;

    #[derive(Clone, PartialEq, Message)]
    struct ExportLogs {
        #[prost(message, repeated, tag = "1")]
        resource_logs: Vec<ResourceLogs>,
    }

    #[derive(Clone, PartialEq, Message)]
    struct ResourceLogs {
        #[prost(message, optional, tag = "1")]
        resource: Option<Resource>,
        #[prost(message, repeated, tag = "2")]
        scope_logs: Vec<ScopeLogs>,
    }

    #[derive(Clone, PartialEq, Message)]
    struct ScopeLogs {
        #[prost(message, optional, tag = "1")]
        scope: Option<Scope>,
        #[prost(message, repeated, tag = "2")]
        log_records: Vec<LogRecord>,
    }

    #[derive(Clone, PartialEq, Message)]
    struct LogRecord {
        #[prost(fixed64, tag = "1")]
        time_unix_nano: u64,
        #[prost(fixed64, tag = "11")]
        observed_time_unix_nano: u64,
        #[prost(message, optional, tag = "5")]
        body: Option<AnyValue>,
        #[prost(message, repeated, tag = "6")]
        attributes: Vec<KeyValue>,
        #[prost(bytes = "vec", tag = "9")]
        trace_id: Vec<u8>,
        #[prost(string, tag = "12")]
        event_name: String,
    }

    #[derive(Clone, PartialEq, Message)]
    struct ExportTraces {
        #[prost(message, repeated, tag = "1")]
        resource_spans: Vec<ResourceSpans>,
    }

    #[derive(Clone, PartialEq, Message)]
    struct ResourceSpans {
        #[prost(message, optional, tag = "1")]
        resource: Option<Resource>,
        #[prost(message, repeated, tag = "2")]
        scope_spans: Vec<ScopeSpans>,
    }

    #[derive(Clone, PartialEq, Message)]
    struct ScopeSpans {
        #[prost(message, optional, tag = "1")]
        scope: Option<Scope>,
        #[prost(message, repeated, tag = "2")]
        spans: Vec<ProtoSpan>,
    }

    #[derive(Clone, PartialEq, Message)]
    struct ProtoSpan {
        #[prost(bytes = "vec", tag = "1")]
        trace_id: Vec<u8>,
        #[prost(bytes = "vec", tag = "2")]
        span_id: Vec<u8>,
        #[prost(bytes = "vec", tag = "4")]
        parent_span_id: Vec<u8>,
        #[prost(string, tag = "5")]
        name: String,
        #[prost(fixed64, tag = "7")]
        start_time_unix_nano: u64,
        #[prost(fixed64, tag = "8")]
        end_time_unix_nano: u64,
        #[prost(message, repeated, tag = "9")]
        attributes: Vec<KeyValue>,
        #[prost(message, repeated, tag = "11")]
        events: Vec<Event>,
    }

    #[derive(Clone, PartialEq, Message)]
    struct Event {
        #[prost(fixed64, tag = "1")]
        time_unix_nano: u64,
        #[prost(string, tag = "2")]
        name: String,
        #[prost(message, repeated, tag = "3")]
        attributes: Vec<KeyValue>,
    }

    #[derive(Clone, PartialEq, Message)]
    struct Resource {
        #[prost(message, repeated, tag = "1")]
        attributes: Vec<KeyValue>,
    }

    #[derive(Clone, PartialEq, Message)]
    struct Scope {
        #[prost(string, tag = "1")]
        name: String,
    }

    #[derive(Clone, PartialEq, Message)]
    struct KeyValue {
        #[prost(string, tag = "1")]
        key: String,
        #[prost(message, optional, tag = "2")]
        value: Option<AnyValue>,
    }

    #[derive(Clone, PartialEq, Message)]
    struct AnyValue {
        #[prost(oneof = "Any", tags = "1, 2, 3, 4, 5, 6, 7")]
        value: Option<Any>,
    }

    #[derive(Clone, PartialEq, prost::Oneof)]
    enum Any {
        #[prost(string, tag = "1")]
        String(String),
        #[prost(bool, tag = "2")]
        Bool(bool),
        #[prost(int64, tag = "3")]
        Int(i64),
        #[prost(double, tag = "4")]
        Double(f64),
        #[prost(message, tag = "5")]
        Array(ArrayValue),
        #[prost(message, tag = "6")]
        List(KeyValueList),
        #[prost(bytes = "vec", tag = "7")]
        Bytes(Vec<u8>),
    }

    #[derive(Clone, PartialEq, Message)]
    struct ArrayValue {
        #[prost(message, repeated, tag = "1")]
        values: Vec<AnyValue>,
    }

    #[derive(Clone, PartialEq, Message)]
    struct KeyValueList {
        #[prost(message, repeated, tag = "1")]
        values: Vec<KeyValue>,
    }

    fn value(v: AnyValue) -> Value {
        match v.value {
            None => Value::Null,
            Some(Any::String(s)) => Value::String(s),
            Some(Any::Bool(b)) => Value::Bool(b),
            Some(Any::Int(i)) => Value::from(i),
            Some(Any::Double(d)) => Value::from(d),
            Some(Any::Array(a)) => Value::Array(a.values.into_iter().map(value).collect()),
            Some(Any::List(l)) => Value::Object(attributes(l.values)),
            Some(Any::Bytes(b)) => Value::String(hex(&b)),
        }
    }

    fn attributes(kvs: Vec<KeyValue>) -> Attributes {
        kvs.into_iter()
            .map(|kv| (kv.key, kv.value.map_or(Value::Null, value)))
            .collect()
    }

    fn origin(resource: Option<&Resource>, scope: Option<&Scope>) -> Origin {
        Origin {
            resource: resource
                .map(|r| attributes(r.attributes.clone()))
                .unwrap_or_default(),
            scope: scope.map(|s| s.name.clone()).unwrap_or_default(),
        }
    }

    /// Both signals' responses: field 1, a partial success of a count and a message.
    #[derive(Clone, PartialEq, Message)]
    struct ExportResponse {
        #[prost(message, optional, tag = "1")]
        partial_success: Option<PartialSuccess>,
    }

    #[derive(Clone, PartialEq, Message)]
    struct PartialSuccess {
        #[prost(int64, tag = "1")]
        rejected: i64,
        #[prost(string, tag = "2")]
        error_message: String,
    }

    pub(super) fn export_response(rejected: i64, why: &str) -> Vec<u8> {
        ExportResponse {
            partial_success: (rejected != 0 || !why.is_empty()).then(|| PartialSuccess {
                rejected,
                error_message: why.to_string(),
            }),
        }
        .encode_to_vec()
    }

    #[cfg(test)]
    pub(super) fn read_response(body: &[u8]) -> Option<(i64, String)> {
        decode::<ExportResponse>(body)
            .ok()?
            .partial_success
            .map(|p| (p.rejected, p.error_message))
    }

    fn decode<M: Message + Default>(body: &[u8]) -> Result<M> {
        M::decode(body).map_err(|e| malformed(&format!("not an OTLP protobuf message: {e}")))
    }

    pub(super) fn logs(body: &[u8]) -> Result<Vec<Log>> {
        let mut out = Vec::new();
        for r in decode::<ExportLogs>(body)?.resource_logs {
            for s in r.scope_logs {
                let origin = origin(r.resource.as_ref(), s.scope.as_ref());
                for l in s.log_records {
                    let attributes = attributes(l.attributes);
                    let at = if l.time_unix_nano == 0 {
                        l.observed_time_unix_nano
                    } else {
                        l.time_unix_nano
                    };
                    out.push(Log {
                        name: log_name(l.event_name, &attributes),
                        at_ms: ms(at),
                        body: l.body.map_or(Value::Null, value),
                        attributes,
                        origin: origin.clone(),
                        trace_id: hex(&l.trace_id),
                    });
                }
            }
        }
        Ok(out)
    }

    pub(super) fn spans(body: &[u8]) -> Result<Vec<Span>> {
        let mut out = Vec::new();
        for r in decode::<ExportTraces>(body)?.resource_spans {
            for s in r.scope_spans {
                let origin = origin(r.resource.as_ref(), s.scope.as_ref());
                for span in s.spans {
                    out.push(Span {
                        name: span.name,
                        trace_id: hex(&span.trace_id),
                        span_id: hex(&span.span_id),
                        parent_id: hex(&span.parent_span_id),
                        start_ms: ms(span.start_time_unix_nano),
                        end_ms: ms(span.end_time_unix_nano),
                        attributes: attributes(span.attributes),
                        events: span
                            .events
                            .into_iter()
                            .map(|e| SpanEvent {
                                name: e.name,
                                at_ms: ms(e.time_unix_nano),
                                attributes: attributes(e.attributes),
                            })
                            .collect(),
                        origin: origin.clone(),
                    });
                }
            }
        }
        Ok(out)
    }

    #[cfg(test)]
    pub(super) mod build {
        //! Encoders for the tests: the same export written as protobuf.
        use super::*;

        fn kv(key: &str, v: Any) -> KeyValue {
            KeyValue {
                key: key.into(),
                value: Some(AnyValue { value: Some(v) }),
            }
        }

        pub fn logs() -> Vec<u8> {
            ExportLogs {
                resource_logs: vec![ResourceLogs {
                    resource: Some(Resource {
                        attributes: vec![kv("service.name", Any::String("claude-code".into()))],
                    }),
                    scope_logs: vec![ScopeLogs {
                        scope: Some(Scope {
                            name: "com.anthropic.claude_code.events".into(),
                        }),
                        log_records: vec![LogRecord {
                            time_unix_nano: 0,
                            observed_time_unix_nano: 1_700_000_000_123_000_000,
                            body: Some(AnyValue {
                                value: Some(Any::String("claude_code.api_request_body".into())),
                            }),
                            attributes: vec![
                                kv("event.name", Any::String("api_request_body".into())),
                                kv("body_length", Any::Int(42)),
                                kv("ok", Any::Bool(true)),
                                kv("ratio", Any::Double(0.5)),
                                kv("raw", Any::Bytes(vec![0xab, 0x01])),
                                kv(
                                    "list",
                                    Any::Array(ArrayValue {
                                        values: vec![AnyValue {
                                            value: Some(Any::String("a".into())),
                                        }],
                                    }),
                                ),
                                kv(
                                    "map",
                                    Any::List(KeyValueList {
                                        values: vec![kv("k", Any::Int(1))],
                                    }),
                                ),
                            ],
                            trace_id: vec![0x0a; 16],
                            event_name: String::new(),
                        }],
                    }],
                }],
            }
            .encode_to_vec()
        }

        pub fn spans() -> Vec<u8> {
            ExportTraces {
                resource_spans: vec![ResourceSpans {
                    resource: None,
                    scope_spans: vec![ScopeSpans {
                        scope: Some(Scope { name: "ai".into() }),
                        spans: vec![ProtoSpan {
                            trace_id: vec![1; 16],
                            span_id: vec![2; 8],
                            parent_span_id: Vec::new(),
                            name: "ai.streamText.doStream".into(),
                            start_time_unix_nano: 2_000_000,
                            end_time_unix_nano: 5_000_000,
                            attributes: vec![kv("ai.response.text", Any::String("hi".into()))],
                            events: vec![Event {
                                time_unix_nano: 3_000_000,
                                name: "api_request_body".into(),
                                attributes: vec![kv("body", Any::String("{}".into()))],
                            }],
                        }],
                    }],
                }],
            }
            .encode_to_vec()
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_content_type_names_its_encoding() {
        assert_eq!(
            Encoding::of("application/json; charset=utf-8"),
            Some(Encoding::Json)
        );
        assert_eq!(
            Encoding::of("Application/X-Protobuf"),
            Some(Encoding::Protobuf)
        );
        assert_eq!(Encoding::of("text/plain"), None);
    }

    #[test]
    fn a_json_and_a_protobuf_logs_export_read_alike() {
        let json_body = json!({"resourceLogs": [{
        "resource": {"attributes": [{"key": "service.name", "value": {"stringValue": "claude-code"}}]},
        "scopeLogs": [{"scope": {"name": "com.anthropic.claude_code.events"}, "logRecords": [{
            "observedTimeUnixNano": "1700000000123000000",
            "body": {"stringValue": "claude_code.api_request_body"},
            "traceId": "0A0A0A0A0A0A0A0A0A0A0A0A0A0A0A0A",
            "attributes": [
                {"key": "event.name", "value": {"stringValue": "api_request_body"}},
                {"key": "body_length", "value": {"intValue": "42"}},
                {"key": "ok", "value": {"boolValue": true}},
                {"key": "ratio", "value": {"doubleValue": 0.5}},
                {"key": "raw", "value": {"bytesValue": "qwE="}},
                {"key": "list", "value": {"arrayValue": {"values": [{"stringValue": "a"}]}}},
                {"key": "map", "value": {"kvlistValue": {"values": [
                    {"key": "k", "value": {"intValue": 1}}]}}}
            ]}]}]}]});
        let from_json = logs(json_body.to_string().as_bytes(), Encoding::Json).unwrap();
        let from_proto = logs(&proto::build::logs(), Encoding::Protobuf).unwrap();
        assert_eq!(from_json, from_proto);
        let log = &from_json[0];
        assert_eq!(log.name, "api_request_body");
        assert_eq!(log.at_ms, 1_700_000_000_123);
        assert_eq!(log.body, json!("claude_code.api_request_body"));
        assert_eq!(log.trace_id, "0a".repeat(16));
        assert_eq!(log.origin.scope, "com.anthropic.claude_code.events");
        assert_eq!(log.origin.resource["service.name"], "claude-code");
        assert_eq!(
            Value::Object(log.attributes.clone()),
            json!({"event.name": "api_request_body", "body_length": 42, "ok": true,
                "ratio": 0.5, "raw": "ab01", "list": ["a"], "map": {"k": 1}})
        );
    }

    #[test]
    fn an_event_name_field_wins_over_the_attribute() {
        let body = json!({"resourceLogs": [{"scopeLogs": [{"logRecords": [{
            "eventName": "claude_code.api_response_body", "timeUnixNano": 5_000_000,
            "attributes": [{"key": "event.name", "value": {"stringValue": "other"}}]}]}]}]});
        let read = logs(body.to_string().as_bytes(), Encoding::Json).unwrap();
        assert_eq!(read[0].name, "claude_code.api_response_body");
        assert_eq!(read[0].at_ms, 5);
    }

    #[test]
    fn a_json_and_a_protobuf_traces_export_read_alike() {
        let json_body = json!({"resourceSpans": [{"scopeSpans": [{"scope": {"name": "ai"},
            "spans": [{"traceId": "01010101010101010101010101010101", "spanId": "0202020202020202",
                "name": "ai.streamText.doStream", "kind": 3,
                "startTimeUnixNano": "2000000", "endTimeUnixNano": 5000000,
                "attributes": [{"key": "ai.response.text", "value": {"stringValue": "hi"}}],
                "events": [{"timeUnixNano": "3000000", "name": "api_request_body",
                    "attributes": [{"key": "body", "value": {"stringValue": "{}"}}]}]}]}]}]});
        let from_json = spans(json_body.to_string().as_bytes(), Encoding::Json).unwrap();
        let from_proto = spans(&proto::build::spans(), Encoding::Protobuf).unwrap();
        assert_eq!(from_json, from_proto);
        let span = &from_json[0];
        assert_eq!(span.parent_id, "");
        assert_eq!((span.start_ms, span.end_ms), (2, 5));
        assert_eq!(span.events[0].name, "api_request_body");
        assert_eq!(span.events[0].attributes["body"], "{}");
    }

    #[test]
    fn a_response_says_what_was_rejected_and_nothing_when_all_was_taken() {
        assert_eq!(export_response(Encoding::Json, Signal::Logs, 0, ""), b"{}");
        let logs: Value =
            serde_json::from_slice(&export_response(Encoding::Json, Signal::Logs, 2, "cut"))
                .unwrap();
        assert_eq!(
            logs,
            json!({"partialSuccess": {"rejectedLogRecords": 2, "errorMessage": "cut"}})
        );
        let spans: Value =
            serde_json::from_slice(&export_response(Encoding::Json, Signal::Traces, 1, "x"))
                .unwrap();
        assert_eq!(spans["partialSuccess"]["rejectedSpans"], 1);
        assert!(export_response(Encoding::Protobuf, Signal::Logs, 0, "").is_empty());
        let proto = export_response(Encoding::Protobuf, Signal::Traces, 3, "why");
        assert_eq!(proto::read_response(&proto), Some((3, "why".into())));
    }

    #[test]
    fn what_is_not_an_export_is_refused() {
        assert!(logs(b"{}", Encoding::Json).is_err());
        assert!(spans(b"{}", Encoding::Json).is_err());
        assert!(logs(b"not json", Encoding::Json).is_err());
        assert!(spans(&[0xff, 0xff, 0xff], Encoding::Protobuf).is_err());
        assert!(logs(&[0x0a, 0x05, 0x01], Encoding::Protobuf).is_err());
    }
}
