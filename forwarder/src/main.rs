use std::process;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, bounded};
use signal_hook::consts::{SIGINT, SIGTERM};
use signal_hook::iterator::Signals;

use akari_forwarder::buffer::Buffer;
use akari_forwarder::config::Config;
use akari_forwarder::forwarder::http::HttpForwarder;
use akari_forwarder::forwarder::{Forwarder, Signal};
use akari_forwarder::receiver::UdpReceiver;
use akari_forwarder::transform;

const DRAIN_TIMEOUT: Duration = Duration::from_secs(5);

fn main() {
    let cfg = match Config::from_env() {
        Ok(cfg) => cfg,
        Err(err) => {
            eprintln!("invalid OTEL_EXPORTER_OTLP_HEADERS: {err}");
            process::exit(1);
        }
    };

    eprintln!("akari-forwarder starting");
    eprintln!("  listen:   {} (UDP)", cfg.listen_addr);
    eprintln!("  endpoint: {} (HTTP/JSON)", cfg.otlp_endpoint);
    eprintln!("  buffer:   {} slots", cfg.buffer_size);
    eprintln!(
        "  batch:    {} max, flush every {:?}",
        cfg.batch_size, cfg.flush_interval
    );
    if !cfg.headers.is_empty() {
        eprintln!("  headers:  {} configured", cfg.headers.len());
    }

    let buf = Buffer::new(cfg.buffer_size);
    let recv = UdpReceiver::new(cfg.listen_addr, buf.clone());
    let stats = recv.stats();
    let fwd = HttpForwarder::new(cfg.otlp_endpoint, cfg.headers);

    // Signal-based shutdown: notifies both the UDP receiver (AtomicBool) and
    // the flush loop (channel) so shutdown wakes immediately.
    let shutdown = Arc::new(AtomicBool::new(false));
    let (shutdown_tx, shutdown_rx) = bounded::<()>(1);

    let mut signals = match Signals::new([SIGINT, SIGTERM]) {
        Ok(s) => s,
        Err(err) => {
            eprintln!("failed to register signal handlers: {err}");
            process::exit(1);
        }
    };
    let signal_shutdown = Arc::clone(&shutdown);
    thread::spawn(move || {
        if signals.forever().next().is_some() {
            signal_shutdown.store(true, Ordering::Relaxed);
            let _ = shutdown_tx.try_send(());
        }
    });

    // Start the UDP receiver on a background thread.
    let recv_shutdown = Arc::clone(&shutdown);
    thread::spawn(move || {
        if let Err(err) = recv.run(&recv_shutdown) {
            eprintln!("UDP receiver error: {err}");
            process::exit(1);
        }
    });

    // Flush loop: dequeue batches and forward them until signaled.
    flush_loop(
        &shutdown,
        &shutdown_rx,
        &buf,
        &fwd,
        cfg.batch_size,
        cfg.flush_interval,
    );

    // Shutdown: drain remaining buffered payloads within a 5s budget.
    eprintln!("shutting down — draining buffer");
    let remaining = buf.drain();
    if !remaining.is_empty() {
        eprintln!("draining {} remaining payloads", remaining.len());
        forward_batch(&remaining, &fwd, Some(Instant::now() + DRAIN_TIMEOUT));
    }

    if let Err(err) = fwd.close() {
        eprintln!("error closing forwarder: {err}");
    }

    eprintln!(
        "stats: packets_received={} bytes_received={} packets_dropped={}",
        stats.packets_received.load(Ordering::Relaxed),
        stats.bytes_received.load(Ordering::Relaxed),
        stats.packets_dropped.load(Ordering::Relaxed),
    );
    eprintln!("akari-forwarder stopped");
}

fn flush_loop(
    shutdown: &AtomicBool,
    shutdown_rx: &Receiver<()>,
    buf: &Buffer,
    fwd: &dyn Forwarder,
    batch_size: usize,
    flush_interval: Duration,
) {
    while !shutdown.load(Ordering::Relaxed) {
        let batch = buf.dequeue_batch_until(batch_size, flush_interval, shutdown_rx);
        if batch.is_empty() {
            continue;
        }
        forward_batch(&batch, fwd, None);
    }
}

fn forward_batch(batch: &[Vec<u8>], fwd: &dyn Forwarder, deadline: Option<Instant>) {
    for payload in batch {
        let timeout_override = match deadline {
            Some(dl) => match dl.checked_duration_since(Instant::now()) {
                Some(rem) if !rem.is_zero() => Some(rem),
                _ => {
                    eprintln!("drain timeout exceeded, dropping remaining payloads");
                    return;
                }
            },
            None => None,
        };

        let res = match transform::transform(payload) {
            Ok(res) => res,
            Err(err) => {
                eprintln!("transform error ({} bytes): {err}", payload.len());
                continue;
            }
        };

        if let Some(traces) = res.traces
            && let Err(err) = fwd.forward(&traces, Signal::Traces, timeout_override)
        {
            eprintln!("forward traces error: {err}");
        }
        if let Some(logs) = res.logs
            && let Err(err) = fwd.forward(&logs, Signal::Logs, timeout_override)
        {
            eprintln!("forward logs error: {err}");
        }
    }
}
