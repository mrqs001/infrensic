//! A small OTLP logs request, as protobuf on stdout: for trying a listener by hand with curl.
//! usage: otlp_body LINES
use std::io::Write;

use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::common::v1::{any_value::Value, AnyValue, KeyValue};
use opentelemetry_proto::tonic::logs::v1::{LogRecord, ResourceLogs, ScopeLogs};
use opentelemetry_proto::tonic::resource::v1::Resource;
use prost::Message;

fn main() {
    let n: u64 = std::env::args().nth(1).and_then(|a| a.parse().ok()).unwrap_or(3);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos() as u64;
    let text = |s: &str| Some(AnyValue { value: Some(Value::StringValue(s.into())) });
    let resource = Resource { attributes: vec![KeyValue { key: "service.name".into(), value: text("by-hand"), ..Default::default() }], ..Default::default() };
    let records = (0..n).map(|i| LogRecord { time_unix_nano: now + i, body: text(&format!("line {i}")), ..Default::default() }).collect();
    let body = ExportLogsServiceRequest { resource_logs: vec![ResourceLogs { resource: Some(resource), scope_logs: vec![ScopeLogs { log_records: records, ..Default::default() }], ..Default::default() }] }.encode_to_vec();
    std::io::stdout().write_all(&body).unwrap();
}
