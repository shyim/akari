use std::collections::BTreeMap;
use std::time::Duration;

use crate::forwarder::{ForwardError, Forwarder, Signal};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_IDLE_CONNS: usize = 10;

/// Sends OTLP JSON payloads to an HTTP endpoint.
pub struct HttpForwarder {
    endpoint: String,
    headers: BTreeMap<String, String>,
    agent: ureq::Agent,
}

impl HttpForwarder {
    /// Creates a new `HttpForwarder` targeting the given OTLP HTTP base URL
    /// (e.g. `"http://localhost:4318"`). The optional headers are added to every
    /// outgoing request (e.g. for authentication via `OTEL_EXPORTER_OTLP_HEADERS`).
    pub fn new(endpoint: impl Into<String>, headers: BTreeMap<String, String>) -> Self {
        let config = ureq::Agent::config_builder()
            .timeout_connect(Some(CONNECT_TIMEOUT))
            .timeout_global(Some(REQUEST_TIMEOUT))
            .max_idle_connections(MAX_IDLE_CONNS)
            .max_idle_connections_per_host(MAX_IDLE_CONNS)
            .http_status_as_error(false)
            .build();

        Self {
            endpoint: endpoint.into().trim_end_matches('/').to_owned(),
            headers,
            agent: ureq::Agent::new_with_config(config),
        }
    }
}

impl Forwarder for HttpForwarder {
    fn forward(
        &self,
        payload: &[u8],
        signal: Signal,
        timeout_override: Option<Duration>,
    ) -> Result<(), ForwardError> {
        let url = format!("{}{}", self.endpoint, signal.path());

        let mut req = self
            .agent
            .post(&url)
            .header("Content-Type", "application/json");
        for (k, v) in &self.headers {
            req = req.header(k.as_str(), v.as_str());
        }
        if let Some(timeout) = timeout_override {
            req = req.config().timeout_global(Some(timeout)).build();
        }

        let mut resp = req
            .send(payload)
            .map_err(|err| ForwardError(format!("sending request: {err}")))?;

        let status = resp.status().as_u16();
        let body = resp.body_mut().read_to_string().unwrap_or_default();

        if !(200..300).contains(&status) {
            return Err(ForwardError(format!(
                "OTLP endpoint returned status {status}: {body}"
            )));
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    #[test]
    fn forwards_traces_and_logs_with_headers() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let server = thread::spawn(move || {
            let mut seen = Vec::new();
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap();
                seen.push(String::from_utf8_lossy(&buf[..n]).into_owned());
                stream
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                    )
                    .unwrap();
            }
            seen
        });

        let mut headers = BTreeMap::new();
        headers.insert("x-api-key".to_owned(), "secret".to_owned());
        let fwd = HttpForwarder::new(format!("http://{addr}"), headers);

        fwd.forward(br#"{"resourceSpans":[]}"#, Signal::Traces, None)
            .unwrap();
        fwd.forward(br#"{"resourceLogs":[]}"#, Signal::Logs, None)
            .unwrap();

        let requests = server.join().unwrap();
        assert!(requests[0].starts_with("POST /v1/traces HTTP/1.1"));
        assert!(
            requests[0]
                .to_ascii_lowercase()
                .contains("x-api-key: secret")
        );
        assert!(requests[1].starts_with("POST /v1/logs HTTP/1.1"));
    }

    #[test]
    fn returns_error_on_non_2xx_status() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            stream
                .write_all(
                    b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 4\r\nConnection: close\r\n\r\nboom",
                )
                .unwrap();
        });

        let fwd = HttpForwarder::new(format!("http://{addr}"), BTreeMap::new());
        let err = fwd
            .forward(br#"{}"#, Signal::Traces, None)
            .unwrap_err()
            .to_string();
        server.join().unwrap();

        assert!(err.contains("500"));
        assert!(err.contains("boom"));
    }
}
