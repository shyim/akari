use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{TcpListener, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use akari_forwarder::buffer::Buffer;
use akari_forwarder::forwarder::http::HttpForwarder;
use akari_forwarder::forwarder::{Forwarder, Signal};
use akari_forwarder::receiver::UdpReceiver;
use akari_forwarder::transform;
use serde_json::Value;

/// Builds a raw msgpack datagram matching the exact wire encoding emitted by
/// `src/udp_export.c` (including `bin8` IDs, `fixmap`/`map16`, and an extra
/// unknown field for forward compatibility).
fn encode_c_style_span_datagram() -> Vec<u8> {
    let mut buf = Vec::new();
    // Root map: 5 entries (v, sn, ti, sp, plus unknown future key "xx")
    buf.push(0x85);
    write_str(&mut buf, "v");
    buf.push(1); // fixint 1
    write_str(&mut buf, "sn");
    write_str(&mut buf, "shop-prod");
    write_str(&mut buf, "ti");
    write_bin(&mut buf, b"0123456789abcdef0123456789abcdef");
    write_str(&mut buf, "xx");
    write_str(&mut buf, "ignored-future-field");
    write_str(&mut buf, "sp");
    buf.push(0x91); // fixarray(1)

    // Span map: 14 fields
    buf.push(0x8e);
    write_str(&mut buf, "s");
    write_bin(&mut buf, b"1111222233334444");
    write_str(&mut buf, "p");
    write_bin(&mut buf, &[0u8; 16]); // null parent (root)
    write_str(&mut buf, "n");
    write_str(&mut buf, "GET /checkout");
    write_str(&mut buf, "k");
    buf.push(2); // SERVER
    write_str(&mut buf, "sc");
    buf.push(0);
    write_str(&mut buf, "sm");
    write_str(&mut buf, "");
    write_str(&mut buf, "ts");
    write_u64(&mut buf, 1_700_000_000_000_000_000);
    write_str(&mut buf, "te");
    write_u64(&mut buf, 1_700_000_000_005_000_000);
    write_str(&mut buf, "hm");
    write_str(&mut buf, "GET");
    write_str(&mut buf, "up");
    write_str(&mut buf, "/checkout");
    write_str(&mut buf, "hc");
    write_u16(&mut buf, 200);
    write_str(&mut buf, "sd");
    buf.push(1);
    write_str(&mut buf, "ly");
    buf.push(0x82); // fixmap(2): app, db
    write_str(&mut buf, "app");
    buf.push(0x92); // fixarray(2)
    write_u32(&mut buf, 3_000_000);
    buf.push(0);
    write_str(&mut buf, "db");
    buf.push(0x92);
    write_u32(&mut buf, 2_000_000);
    buf.push(4);
    write_str(&mut buf, "unknown_span_key");
    buf.push(0xc0); // nil

    buf
}

fn write_str(buf: &mut Vec<u8>, s: &str) {
    let b = s.as_bytes();
    assert!(b.len() <= 31);
    buf.push(0xa0 | b.len() as u8);
    buf.extend_from_slice(b);
}

fn write_bin(buf: &mut Vec<u8>, data: &[u8]) {
    assert!(data.len() <= 255);
    buf.push(0xc4);
    buf.push(data.len() as u8);
    buf.extend_from_slice(data);
}

fn write_u16(buf: &mut Vec<u8>, v: u16) {
    buf.push(0xcd);
    buf.extend_from_slice(&v.to_be_bytes());
}

fn write_u32(buf: &mut Vec<u8>, v: u32) {
    buf.push(0xce);
    buf.extend_from_slice(&v.to_be_bytes());
}

fn write_u64(buf: &mut Vec<u8>, v: u64) {
    buf.push(0xcf);
    buf.extend_from_slice(&v.to_be_bytes());
}

#[test]
fn end_to_end_udp_transform_http() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let http_addr = listener.local_addr().unwrap();

    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut raw = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            let n = stream.read(&mut chunk).unwrap();
            if n == 0 {
                break;
            }
            raw.extend_from_slice(&chunk[..n]);
            if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                let header_str = String::from_utf8_lossy(&raw[..pos]);
                let content_len = header_str
                    .lines()
                    .find_map(|line| {
                        let (k, v) = line.split_once(':')?;
                        if k.eq_ignore_ascii_case("content-length") {
                            v.trim().parse::<usize>().ok()
                        } else {
                            None
                        }
                    })
                    .unwrap_or(0);
                if raw.len() >= pos + 4 + content_len {
                    break;
                }
            }
        }
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
            .unwrap();
        raw
    });

    let buf = Buffer::new(16);
    let recv = UdpReceiver::new("127.0.0.1:0", buf.clone());
    let (socket, udp_addr) = recv.bind().unwrap();
    socket
        .set_read_timeout(Some(Duration::from_millis(50)))
        .unwrap();
    let shutdown = Arc::new(AtomicBool::new(false));
    let recv_shutdown = Arc::clone(&shutdown);
    let recv_thread = thread::spawn(move || recv.run_with_socket(socket, &recv_shutdown));

    // Send raw C-style msgpack datagram over UDP.
    let datagram = encode_c_style_span_datagram();
    let udp_sender = UdpSocket::bind("127.0.0.1:0").unwrap();
    udp_sender.send_to(&datagram, udp_addr).unwrap();

    // Receive, transform, and forward over HTTP.
    let batch = buf.dequeue_batch(1, Duration::from_secs(1));
    assert_eq!(batch.len(), 1);

    let res = transform::transform(&batch[0]).unwrap();
    let traces = res.traces.expect("expected traces JSON");
    assert!(res.logs.is_none());

    let mut headers = BTreeMap::new();
    headers.insert("x-tenant".to_owned(), "acme corp".to_owned());
    let fwd = HttpForwarder::new(format!("http://{http_addr}"), headers);
    fwd.forward(&traces, Signal::Traces, None).unwrap();

    shutdown.store(true, Ordering::Relaxed);
    recv_thread.join().unwrap().unwrap();

    let raw_http = server.join().unwrap();
    let split = raw_http.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let req_headers = String::from_utf8_lossy(&raw_http[..split]);
    let req_body: Value = serde_json::from_slice(&raw_http[split + 4..]).unwrap();

    assert!(req_headers.starts_with("POST /v1/traces HTTP/1.1"));
    assert!(
        req_headers
            .to_ascii_lowercase()
            .contains("x-tenant: acme corp")
    );

    let span = &req_body["resourceSpans"][0]["scopeSpans"][0]["spans"][0];
    assert_eq!(span["traceId"], "0123456789abcdef0123456789abcdef");
    assert_eq!(span["spanId"], "1111222233334444");
    assert!(span.get("parentSpanId").is_none());
    assert_eq!(span["name"], "GET /checkout");
    assert_eq!(span["kind"], 2);
    assert_eq!(span["startTimeUnixNano"], "1700000000000000000");

    let attrs = span["attributes"].as_array().unwrap();
    let has = |k: &str, field: &str, expected: Value| {
        attrs
            .iter()
            .any(|a| a["key"] == k && a["value"][field] == expected)
    };
    assert!(has(
        "http.request.method",
        "stringValue",
        Value::from("GET")
    ));
    assert!(has("url.path", "stringValue", Value::from("/checkout")));
    assert!(has(
        "http.response.status_code",
        "intValue",
        Value::from("200")
    ));
    assert!(has("akari.sampled", "intValue", Value::from("1")));
    assert!(has(
        "akari.layer.app.duration_ms",
        "doubleValue",
        Value::from(3.0)
    ));
    assert!(has(
        "akari.layer.db.duration_ms",
        "doubleValue",
        Value::from(2.0)
    ));
    assert!(has("akari.layer.db.count", "intValue", Value::from("4")));
}
