//! The three Hindsight calls the plugin makes (OpenAPI 1.4).

use std::time::Duration;

use serde_json::{json, Value};
use ureq::tls::{RootCerts, TlsConfig};

/// Shared between a host's addresses. Windows takes about 2 s to give up on a
/// refused one, and `localhost` has two.
const CONNECT_WAIT: Duration = Duration::from_secs(4);

/// Why a call failed; `status` is None when no answer came.
#[derive(Debug)]
pub struct Failure {
    pub status: Option<u16>,
    pub why: String,
}

impl Failure {
    pub fn may_pass(&self) -> bool {
        matches!(self.status, None | Some(408 | 429 | 500..))
    }
}

impl From<Failure> for String {
    fn from(failure: Failure) -> Self {
        failure.why
    }
}

/// Where the server is and how to sign in to it.
#[derive(Clone, PartialEq)]
pub struct Server {
    pub url: String,
    pub key: Option<String>,
}

impl Server {
    /// `operation` is a UUID: sending it again does not save the item twice.
    pub fn retain(
        &self,
        bank: &str,
        item: &Value,
        operation: &str,
        wait: Duration,
    ) -> Result<(), Failure> {
        let body = json!({"items": [item], "async": true, "operation_id": operation});
        self.post(bank, "memories", &body, wait).map(drop)
    }

    /// The memories matching `query`, best first. None yet for a bank that
    /// nothing has been saved to.
    pub fn recall(
        &self,
        bank: &str,
        query: &str,
        budget: &str,
        max_tokens: u32,
        wait: Duration,
    ) -> Result<Vec<String>, Failure> {
        let body = json!({
            "query": query,
            "budget": budget,
            "max_tokens": max_tokens,
            "include": {"entities": null},
        });
        let reply = match self.post(bank, "memories/recall", &body, wait) {
            Err(failure)
                if failure
                    .why
                    .contains(&format!("\"Bank '{bank}' not found\"")) =>
            {
                return Ok(Vec::new())
            }
            reply => reply?,
        };
        let results = reply["results"].as_array().ok_or_else(|| Failure {
            status: Some(200),
            why: "the server's answer has no results".into(),
        })?;
        Ok(results
            .iter()
            .filter_map(|r| r["text"].as_str())
            .map(str::to_string)
            .collect())
    }

    pub fn reflect(&self, bank: &str, query: &str, wait: Duration) -> Result<String, String> {
        let body = json!({"query": query, "budget": "low"});
        let reply = self.post(bank, "reflect", &body, wait)?;
        reply["text"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| "the server's answer has no text".to_string())
    }

    fn post(&self, bank: &str, path: &str, body: &Value, wait: Duration) -> Result<Value, Failure> {
        let base = self.url.trim_end_matches('/');
        if !base.starts_with("http://") && !base.starts_with("https://") {
            return Err(Failure {
                status: Some(400),
                why: "the server address must start with http:// or https://".into(),
            });
        }
        // No redirects and no proxy: the key goes to the configured server only.
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(wait))
            .timeout_connect(Some(CONNECT_WAIT))
            // The OS's trust, so a private CA installed there is accepted.
            .tls_config(
                TlsConfig::builder()
                    .root_certs(RootCerts::PlatformVerifier)
                    .build(),
            )
            .max_redirects(0)
            .max_redirects_will_error(false)
            .http_status_as_error(false)
            .proxy(None)
            .build()
            .into();
        let mut request = agent.post(format!(
            "{base}/v1/default/banks/{}/{path}",
            encode_segment(bank)
        ));
        if let Some(key) = &self.key {
            request = request.header("Authorization", format!("Bearer {key}"));
        }
        let mut response = request.send_json(body).map_err(|e| Failure {
            status: None,
            why: self.redact(&format!("the Hindsight server was not reached: {e}")),
        })?;
        let status = response.status();
        let failed = |why| Failure {
            status: Some(status.as_u16()),
            why,
        };
        if !status.is_success() {
            let said = response.body_mut().read_to_string().unwrap_or_default();
            // Redacted before it is cut, so no part of an echoed key survives.
            let said: String = self.redact(&said).chars().take(300).collect();
            return Err(failed(format!(
                "the Hindsight server answered {status}: {said}"
            )));
        }
        response.body_mut().read_json().map_err(|e| {
            failed(self.redact(&format!("the Hindsight server's answer is not JSON: {e}")))
        })
    }

    fn redact(&self, text: &str) -> String {
        match &self.key {
            Some(key) => text.replace(key.as_str(), "[API key]"),
            None => text.to_string(),
        }
    }
}

/// Everything but RFC 3986's unreserved characters, percent-encoded.
pub fn encode_segment(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                char::from(b).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bank_id_is_one_path_segment() {
        assert_eq!(
            encode_segment("coding-agent::my app/é?#%"),
            "coding-agent%3A%3Amy%20app%2F%C3%A9%3F%23%25"
        );
    }

    #[test]
    fn https_is_spoken_rather_than_refused() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("https://{}", listener.local_addr().unwrap());
        let hello = std::thread::spawn(move || {
            let mut first = [0];
            let (mut stream, _) = listener.accept().unwrap();
            std::io::Read::read_exact(&mut stream, &mut first).unwrap();
            first[0]
        });
        let server = Server { url, key: None };
        assert!(server.reflect("b", "q", Duration::from_secs(5)).is_err());
        // 0x16 opens a TLS handshake.
        assert_eq!(hello.join().unwrap(), 0x16);
    }

    #[test]
    fn a_key_never_shows_in_an_error() {
        let server = Server {
            url: "ftp://example".into(),
            key: Some("sk-secret".into()),
        };
        assert_eq!(server.redact("bad sk-secret here"), "bad [API key] here");
        assert!(server.reflect("b", "q", Duration::from_secs(1)).is_err());
    }
}
