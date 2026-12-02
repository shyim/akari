use std::collections::BTreeMap;
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeaderError(pub String);

impl fmt::Display for HeaderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for HeaderError {}

/// Parses the value of `OTEL_EXPORTER_OTLP_HEADERS` into a header map.
///
/// Per the OpenTelemetry specification the value is a comma-separated list of
/// `key=value` pairs, matching the W3C Baggage format. Keys and values may be
/// surrounded by whitespace (which is trimmed) and values are percent-decoded.
///
/// Example: `api-key=secret,x-tenant=acme%20corp`
pub fn parse_headers(raw: &str) -> Result<BTreeMap<String, String>, HeaderError> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(BTreeMap::new());
    }

    let mut headers = BTreeMap::new();
    for pair in raw.split(',') {
        let pair = pair.trim();
        if pair.is_empty() {
            continue;
        }

        let Some((key, value)) = pair.split_once('=') else {
            return Err(HeaderError(format!(
                "invalid header {pair:?}: expected key=value"
            )));
        };

        let key = key.trim();
        if key.is_empty() {
            return Err(HeaderError(format!("invalid header {pair:?}: empty key")));
        }

        let value = value.trim();
        let decoded = percent_decode(value)
            .map_err(|err| HeaderError(format!("invalid header value for {key:?}: {err}")))?;

        headers.insert(key.to_owned(), decoded);
    }

    Ok(headers)
}

/// Percent-decodes a string (matching Go's `url.PathUnescape`: decodes `%XX`
/// sequences and leaves `+` literal).
fn percent_decode(input: &str) -> Result<String, String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err(format!("invalid URL escape {:?}", &input[i..]));
            }
            let hi = hex_val(bytes[i + 1])
                .ok_or_else(|| format!("invalid URL escape {:?}", &input[i..i + 3]))?;
            let lo = hex_val(bytes[i + 2])
                .ok_or_else(|| format!("invalid URL escape {:?}", &input[i..i + 3]))?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }

    String::from_utf8(out).map_err(|err| format!("invalid UTF-8 after percent-decoding: {err}"))
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn parse_headers_cases() {
        assert_eq!(parse_headers("").unwrap(), map(&[]));
        assert_eq!(
            parse_headers("api-key=secret").unwrap(),
            map(&[("api-key", "secret")])
        );
        assert_eq!(
            parse_headers("api-key=secret,x-tenant=acme").unwrap(),
            map(&[("api-key", "secret"), ("x-tenant", "acme")])
        );
        assert_eq!(
            parse_headers(" api-key = secret , x-tenant = acme ").unwrap(),
            map(&[("api-key", "secret"), ("x-tenant", "acme")])
        );
        assert_eq!(
            parse_headers("x-tenant=acme%20corp").unwrap(),
            map(&[("x-tenant", "acme corp")])
        );
        assert_eq!(
            parse_headers("authorization=Basic dXNlcjpwYXNz==").unwrap(),
            map(&[("authorization", "Basic dXNlcjpwYXNz==")])
        );
        assert_eq!(
            parse_headers("api-key=secret,").unwrap(),
            map(&[("api-key", "secret")])
        );
        assert_eq!(
            parse_headers("x-plus=a+b").unwrap(),
            map(&[("x-plus", "a+b")])
        );

        assert!(parse_headers("api-key").is_err());
        assert!(parse_headers("=secret").is_err());
        assert!(parse_headers("api-key=bad%2").is_err());
        assert!(parse_headers("api-key=bad%ZZ").is_err());
    }
}
