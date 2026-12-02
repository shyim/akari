pub mod headers;
pub mod http;

use std::fmt;
use std::time::Duration;

/// Identifies which OTLP signal a payload belongs to, selecting the destination
/// endpoint (`/v1/traces` vs `/v1/logs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    Traces,
    Logs,
}

impl Signal {
    pub const fn path(self) -> &'static str {
        match self {
            Signal::Traces => "/v1/traces",
            Signal::Logs => "/v1/logs",
        }
    }
}

#[derive(Debug)]
pub struct ForwardError(pub String);

impl fmt::Display for ForwardError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ForwardError {}

/// Sends OTLP payloads to a backend collector.
pub trait Forwarder {
    fn forward(
        &self,
        payload: &[u8],
        signal: Signal,
        timeout_override: Option<Duration>,
    ) -> Result<(), ForwardError>;

    fn close(&self) -> Result<(), ForwardError> {
        Ok(())
    }
}
