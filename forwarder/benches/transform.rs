use std::borrow::Cow;

use akari_forwarder::transform::{Datagram, LayerSummary, LogAttr, LogRecord, Span, transform};
use divan::counter::BytesCount;

fn main() {
    divan::main();
}

const TRACE_ID: &[u8] = b"0123456789abcdef0123456789abcdef";

fn benchmark_datagram(count: usize, logs: bool) -> Datagram<'static> {
    let mut dg = Datagram {
        version: 1,
        service_name: Cow::Borrowed("checkout"),
        trace_id: Cow::Borrowed(TRACE_ID),
        spans: Vec::new(),
        logs: Vec::new(),
    };

    for i in 0..count {
        let span_id = format!("{:016x}", i + 1).into_bytes();
        if logs {
            dg.logs.push(LogRecord {
                time_ns: 1_800_000_000_000_000_000 + (i as u64) * 1000,
                severity_text: Cow::Borrowed("warning"),
                body: Cow::Borrowed("Payment gateway retry scheduled"),
                trace_id: Cow::Borrowed(TRACE_ID),
                span_id: Cow::Owned(span_id),
                attributes: vec![
                    LogAttr {
                        key: Cow::Borrowed("tenant"),
                        value: Cow::Borrowed("acme"),
                    },
                    LogAttr {
                        key: Cow::Borrowed("attempt"),
                        value: Cow::Borrowed("2"),
                    },
                ],
            });
            continue;
        }

        let mut span = Span {
            span_id: Cow::Owned(span_id),
            parent_span_id: Cow::Borrowed(b"fedcba9876543210"),
            name: Cow::Borrowed("PDO::query"),
            kind: 3,
            start_ns: 1_800_000_000_000_000_000 + (i as u64) * 1000,
            end_ns: 1_800_000_000_000_500_000 + (i as u64) * 1000,
            function: Cow::Borrowed("query"),
            namespace: Cow::Borrowed("PDO"),
            filepath: Cow::Borrowed("/app/src/Checkout.php"),
            lineno: 42,
            db_system: Cow::Borrowed("mysql"),
            db_name: Cow::Borrowed("shop"),
            db_user: Cow::Borrowed("app"),
            db_statement: Cow::Borrowed("SELECT id, name, price FROM products WHERE id = ?"),
            custom_tags: vec![LogAttr {
                key: Cow::Borrowed("tenant"),
                value: Cow::Borrowed("acme"),
            }],
            ..Default::default()
        };

        if i == 0 {
            span.name = Cow::Borrowed("GET /checkout");
            span.kind = 2;
            span.parent_span_id = Cow::Borrowed(&[]);
            span.db_system = Cow::Borrowed("");
            span.db_name = Cow::Borrowed("");
            span.db_user = Cow::Borrowed("");
            span.db_statement = Cow::Borrowed("");
            span.http_method = Cow::Borrowed("GET");
            span.url_path = Cow::Borrowed("/checkout");
            span.url_scheme = Cow::Borrowed("https");
            span.server_addr = Cow::Borrowed("shop.example");
            span.status_http = 200;
            span.php_version = Cow::Borrowed("8.5.10");
            span.php_sapi = Cow::Borrowed("fpm-fcgi");
            span.sampled = 1;
            let mut layers = LayerSummary::default();
            layers.insert("app", 300_000, 0);
            layers.insert("db", 200_000, (count - 1) as u64);
            span.layers = layers;
        }

        dg.spans.push(span);
    }

    dg
}

#[divan::bench(args = [1, 16, 64])]
fn transform_traces(bencher: divan::Bencher, count: usize) {
    let payload = rmp_serde::to_vec_named(&benchmark_datagram(count, false)).unwrap();
    assert!(
        payload.len() <= 65507,
        "fixture exceeds the UDP payload limit"
    );

    bencher
        .counter(BytesCount::new(payload.len()))
        .bench_local(|| transform(divan::black_box(&payload)).unwrap());
}

#[divan::bench(args = [1, 16, 64])]
fn transform_logs(bencher: divan::Bencher, count: usize) {
    let payload = rmp_serde::to_vec_named(&benchmark_datagram(count, true)).unwrap();
    assert!(
        payload.len() <= 65507,
        "fixture exceeds the UDP payload limit"
    );

    bencher
        .counter(BytesCount::new(payload.len()))
        .bench_local(|| transform(divan::black_box(&payload)).unwrap());
}
