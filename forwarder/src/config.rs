use std::collections::BTreeMap;
use std::env;
use std::time::Duration;

use crate::forwarder::headers::{HeaderError, parse_headers};

pub const DEFAULT_LISTEN: &str = "127.0.0.1:4319";
pub const DEFAULT_OTLP_ENDPOINT: &str = "http://localhost:4318";
pub const DEFAULT_BUFFER_SIZE: usize = 16384;
pub const DEFAULT_BATCH_SIZE: usize = 64;
pub const DEFAULT_FLUSH_INTERVAL: Duration = Duration::from_millis(100);

/// Runtime configuration parsed from environment variables.
#[derive(Debug, Clone)]
pub struct Config {
    pub listen_addr: String,
    pub otlp_endpoint: String,
    pub buffer_size: usize,
    pub batch_size: usize,
    pub flush_interval: Duration,
    pub headers: BTreeMap<String, String>,
}

impl Config {
    pub fn from_env() -> Result<Self, HeaderError> {
        let listen_addr = env_or_default("OTEL_FORWARDER_LISTEN", DEFAULT_LISTEN);
        let otlp_endpoint = env_or_default("OTEL_EXPORTER_OTLP_ENDPOINT", DEFAULT_OTLP_ENDPOINT);
        let buffer_size = env_or_default_usize("OTEL_FORWARDER_BUFFER_SIZE", DEFAULT_BUFFER_SIZE);
        let batch_size = env_or_default_usize("OTEL_FORWARDER_BATCH_SIZE", DEFAULT_BATCH_SIZE);
        let flush_interval =
            env_or_default_duration("OTEL_FORWARDER_FLUSH_INTERVAL", DEFAULT_FLUSH_INTERVAL);

        let raw_headers = env::var("OTEL_EXPORTER_OTLP_HEADERS").unwrap_or_default();
        let headers = parse_headers(&raw_headers)?;

        Ok(Self {
            listen_addr,
            otlp_endpoint,
            buffer_size,
            batch_size,
            flush_interval,
            headers,
        })
    }
}

fn env_or_default(key: &str, default_val: &str) -> String {
    match env::var(key) {
        Ok(v) if !v.is_empty() => v,
        _ => default_val.to_owned(),
    }
}

fn env_or_default_usize(key: &str, default_val: usize) -> usize {
    match env::var(key) {
        Ok(v) if !v.is_empty() => match v.parse::<usize>() {
            Ok(n) if n > 0 => n,
            _ => {
                eprintln!("warning: invalid integer for {key}={v:?}, using default {default_val}");
                default_val
            }
        },
        _ => default_val,
    }
}

fn env_or_default_duration(key: &str, default_val: Duration) -> Duration {
    match env::var(key) {
        Ok(v) if !v.is_empty() => match parse_duration(&v) {
            Ok(d) => d,
            Err(_) => {
                eprintln!(
                    "warning: invalid duration for {key}={v:?}, using default {default_val:?}"
                );
                default_val
            }
        },
        _ => default_val,
    }
}

/// Parses a Go-compatible duration string such as `"100ms"`, `"1.5s"`, `"1m30s"`, `"500us"`.
pub fn parse_duration(raw: &str) -> Result<Duration, String> {
    let s = raw.trim();
    if s.is_empty() {
        return Err("empty duration".to_owned());
    }
    if s == "0" {
        return Ok(Duration::ZERO);
    }
    if s.starts_with('-') {
        return Err(format!("negative duration not allowed: {raw:?}"));
    }
    let mut rest = s.strip_prefix('+').unwrap_or(s);
    if rest.is_empty() {
        return Err(format!("invalid duration: {raw:?}"));
    }

    let mut total_nanos: f64 = 0.0;

    while !rest.is_empty() {
        // Parse integer and optional fractional part.
        let num_end = rest
            .find(|c: char| !c.is_ascii_digit() && c != '.')
            .unwrap_or(rest.len());
        let num_str = &rest[..num_end];
        if num_str.is_empty() || num_str == "." {
            return Err(format!("invalid duration number in {raw:?}"));
        }
        let val: f64 = num_str
            .parse()
            .map_err(|_| format!("invalid duration number {num_str:?} in {raw:?}"))?;
        rest = &rest[num_end..];

        // Parse unit suffix.
        let unit_end = rest
            .find(|c: char| c.is_ascii_digit() || c == '.')
            .unwrap_or(rest.len());
        let unit = &rest[..unit_end];
        let multiplier: f64 = match unit {
            "ns" => 1.0,
            "us" | "µs" | "μs" => 1_000.0,
            "ms" => 1_000_000.0,
            "s" => 1_000_000_000.0,
            "m" => 60.0 * 1_000_000_000.0,
            "h" => 3600.0 * 1_000_000_000.0,
            "" => return Err(format!("missing unit in duration {raw:?}")),
            other => return Err(format!("unknown unit {other:?} in duration {raw:?}")),
        };
        rest = &rest[unit_end..];

        total_nanos += val * multiplier;
        if !total_nanos.is_finite() || total_nanos > u64::MAX as f64 {
            return Err(format!("duration overflow in {raw:?}"));
        }
    }

    Ok(Duration::from_nanos(total_nanos.round() as u64))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_duration_cases() {
        assert_eq!(parse_duration("0").unwrap(), Duration::ZERO);
        assert_eq!(parse_duration("100ms").unwrap(), Duration::from_millis(100));
        assert_eq!(parse_duration("1s").unwrap(), Duration::from_secs(1));
        assert_eq!(parse_duration("1.5s").unwrap(), Duration::from_millis(1500));
        assert_eq!(parse_duration("500us").unwrap(), Duration::from_micros(500));
        assert_eq!(parse_duration("500µs").unwrap(), Duration::from_micros(500));
        assert_eq!(parse_duration("250ns").unwrap(), Duration::from_nanos(250));
        assert_eq!(parse_duration("1m30s").unwrap(), Duration::from_secs(90));
        assert_eq!(parse_duration("2h").unwrap(), Duration::from_secs(7200));

        assert!(parse_duration("").is_err());
        assert!(parse_duration("100").is_err());
        assert!(parse_duration("-10ms").is_err());
        assert!(parse_duration("10d").is_err());
    }
}
