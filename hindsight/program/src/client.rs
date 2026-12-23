//! The Hindsight calls the plugin makes (OpenAPI 1.4).

use std::time::Duration;

use serde_json::{json, Value};
use ureq::tls::{RootCerts, TlsConfig};
use uuid::Uuid;

/// Shared between a host's addresses. Windows takes about 2 s to give up on a
/// refused one, and `localhost` has two.
const CONNECT_WAIT: Duration = Duration::from_secs(4);
/// The largest answer read: a long chat's whole text can come back.
const MAX_ANSWER: u64 = 64 * 1024 * 1024;
/// The most operations one listing answers with.
const PAGE: usize = 100;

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

    /// The bank, document or operation asked for is not there. A bare
    /// "Not Found" is another thing: no such path, so a wrong address.
    fn gone(&self) -> bool {
        self.status == Some(404) && self.why.contains("not found")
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
    /// The id of a server whose address can change, such as one this plugin
    /// runs: what is queued for it must not be stranded by a new port.
    pub known_as: Option<String>,
}

/// A save the server has not finished working through.
pub struct Operation {
    pub id: String,
    pub processing: bool,
}

/// How a save ended on the server, if it has.
pub enum Outcome {
    Working,
    Done,
    Failed(String),
}

enum Method<'a> {
    Get,
    Post(&'a Value),
    Delete,
}

impl Server {
    /// Names this server in files without giving its address away.
    pub fn id(&self) -> String {
        if let Some(id) = &self.known_as {
            return id.clone();
        }
        let (scheme, rest) = self.url.split_once("://").unwrap_or(("", &self.url));
        let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
        let host = host.rsplit('@').next().unwrap_or(host);
        let (scheme, host) = (scheme.to_ascii_lowercase(), host.to_ascii_lowercase());
        let usual = if scheme == "https" { ":443" } else { ":80" };
        let host = host.strip_suffix(usual).unwrap_or(&host);
        let path = path.trim_end_matches('/');
        let url = format!("{scheme}://{host}/{path}");
        Uuid::new_v5(&Uuid::NAMESPACE_URL, url.as_bytes()).to_string()
    }

    /// Whether the server takes our key, or lets us in without one.
    pub fn check(&self, wait: Duration) -> Result<(), Failure> {
        let answer = match self.send(Method::Get, "v1/default/banks?limit=1", wait) {
            // A key for some banks only may not list them.
            Err(failure) if failure.status == Some(403) => return Ok(()),
            answer => answer?,
        };
        answer["banks"].as_array().map(drop).ok_or_else(|| Failure {
            status: Some(200),
            why: "what answers there is not a Hindsight server".into(),
        })
    }

    pub fn is_healthy(&self, wait: Duration) -> bool {
        let answer = self.send(Method::Get, "health", wait);
        answer.is_ok_and(|a| a["status"] == "healthy")
    }

    /// Whether a Hindsight server answers there, asked without the key.
    pub fn is_hindsight(&self, wait: Duration) -> bool {
        let stranger = Server {
            key: None,
            ..self.clone()
        };
        let version = stranger.send(Method::Get, "version", wait);
        version.is_ok_and(|v| v["api_version"].is_string()) && stranger.is_healthy(wait)
    }

    /// Has the server ask its language model something small.
    pub fn test_model(&self, bank: &str, wait: Duration) -> Result<(), String> {
        let answer = self.call(Method::Post(&json!({})), bank, "health/llm", wait)?;
        let asked = answer["operations"]
            .as_array()
            .map_or(&[][..], Vec::as_slice);
        let failed = asked.iter().find(|o| o["ok"] != true);
        match failed.map(|o| o["status"].as_str().unwrap_or("")) {
            None if asked.is_empty() => Err("The server did not say.".into()),
            None => Ok(()),
            Some("auth_failed") => Err("The model did not accept the sign-in or the key.".into()),
            Some("timeout") => Err("The model did not answer in time.".into()),
            Some("not_configured") => Err("No language model is chosen.".into()),
            Some(_) => Err("The model was not reached, or does not know the name you gave.".into()),
        }
    }

    /// Whether the address can be called at all.
    pub fn speaks_http(&self) -> bool {
        self.url.starts_with("http://") || self.url.starts_with("https://")
    }

    /// `operation` is a UUID: sending it again does not save the item twice.
    pub fn retain(
        &self,
        bank: &str,
        item: &Value,
        operation: &str,
        wait: Duration,
    ) -> Result<(), Failure> {
        let body = json!({"items": [item], "async": true, "operation_id": operation});
        self.call(Method::Post(&body), bank, "memories", wait)
            .map(drop)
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
        let reply = match self.call(Method::Post(&body), bank, "memories/recall", wait) {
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
        let reply = self.call(Method::Post(&body), bank, "reflect", wait)?;
        reply["text"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| "the server's answer has no text".to_string())
    }

    /// The saves of `document` that are waiting or being worked through.
    pub fn unfinished(
        &self,
        bank: &str,
        document: &str,
        wait: Duration,
    ) -> Result<Vec<Operation>, Failure> {
        let mut found = Vec::new();
        // In this order one that starts in between is seen twice, not never.
        for status in ["pending", "processing"] {
            let mut offset = 0;
            loop {
                let path = format!(
                    "operations?status={status}&type=retain&exclude_parents=true&limit={PAGE}&offset={offset}"
                );
                let page = match self.call(Method::Get, bank, &path, wait) {
                    Err(failure) if failure.gone() => return Ok(found),
                    page => page?,
                };
                let listed = page["operations"].as_array().map_or(&[][..], Vec::as_slice);
                let ours = listed.iter().filter(|o| o["document_id"] == document);
                found.extend(ours.filter_map(|o| {
                    Some(Operation {
                        id: o["id"].as_str()?.to_string(),
                        processing: status == "processing",
                    })
                }));
                offset += PAGE;
                if listed.len() < PAGE {
                    break;
                }
            }
        }
        Ok(found)
    }

    /// Ok as well when it is over already.
    pub fn cancel(&self, bank: &str, operation: &str, wait: Duration) -> Result<(), Failure> {
        let path = format!("operations/{}", encode_segment(operation));
        match self.call(Method::Delete, bank, &path, wait) {
            Err(failure) if failure.gone() || failure.status == Some(409) => Ok(()),
            answer => answer.map(drop),
        }
    }

    pub fn outcome(&self, bank: &str, operation: &str, wait: Duration) -> Result<Outcome, Failure> {
        let path = format!("operations/{}", encode_segment(operation));
        let answer = self.call(Method::Get, bank, &path, wait)?;
        Ok(match answer["status"].as_str().unwrap_or("") {
            // Not found: finished so long ago that the server forgot it.
            "completed" | "cancelled" | "not_found" => Outcome::Done,
            "failed" => {
                let why = answer["error_message"]
                    .as_str()
                    .unwrap_or("no reason given");
                Outcome::Failed(self.redact(why).chars().take(300).collect())
            }
            _ => Outcome::Working,
        })
    }

    /// Has the server work through a failed save again.
    pub fn retry(&self, bank: &str, operation: &str, wait: Duration) -> Result<(), Failure> {
        let path = format!("operations/{}/retry", encode_segment(operation));
        self.call(Method::Post(&json!({})), bank, &path, wait)
            .map(drop)
    }

    /// None when there is no such document. Its text is None on a server that
    /// does not keep it.
    pub fn document(
        &self,
        bank: &str,
        document: &str,
        wait: Duration,
    ) -> Result<Option<Option<String>>, Failure> {
        let path = format!("documents/{}", encode_segment(document));
        match self.call(Method::Get, bank, &path, wait) {
            Err(failure) if failure.gone() => Ok(None),
            answer => Ok(Some(answer?["original_text"].as_str().map(str::to_string))),
        }
    }

    /// Deletes a document and every memory drawn from it. False when there was
    /// none.
    pub fn delete_document(
        &self,
        bank: &str,
        document: &str,
        wait: Duration,
    ) -> Result<bool, Failure> {
        let path = format!("documents/{}", encode_segment(document));
        match self.call(Method::Delete, bank, &path, wait) {
            Err(failure) if failure.gone() => Ok(false),
            answer => answer.map(|_| true),
        }
    }

    fn call(
        &self,
        method: Method,
        bank: &str,
        path: &str,
        wait: Duration,
    ) -> Result<Value, Failure> {
        let path = format!("v1/default/banks/{}/{path}", encode_segment(bank));
        self.send(method, &path, wait)
    }

    fn send(&self, method: Method, path: &str, wait: Duration) -> Result<Value, Failure> {
        let base = self.url.trim_end_matches('/');
        if !self.speaks_http() {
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
        let url = format!("{base}/{path}");
        let bearer = self.key.as_ref().map(|key| format!("Bearer {key}"));
        let sent = match method {
            Method::Post(body) => {
                let mut request = agent.post(url);
                if let Some(bearer) = &bearer {
                    request = request.header("Authorization", bearer);
                }
                request.send_json(body)
            }
            bare => {
                let mut request = match bare {
                    Method::Delete => agent.delete(url),
                    _ => agent.get(url),
                };
                if let Some(bearer) = &bearer {
                    request = request.header("Authorization", bearer);
                }
                request.call()
            }
        };
        let mut response = sent.map_err(|e| Failure {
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
        let answer = response.body_mut().with_config().limit(MAX_ANSWER);
        answer.read_json().map_err(|e| {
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
    fn a_server_is_the_same_however_its_address_is_written() {
        let at = |url: &str, known_as: Option<&str>| Server {
            url: url.into(),
            key: None,
            known_as: known_as.map(str::to_string),
        };
        let id = |url: &str| at(url, None).id();
        assert_eq!(at("http://127.0.0.1:1", Some("x")).id(), "x");
        let plain = id("https://memory.example/api");
        for same in [
            "HTTPS://Memory.Example/api/",
            "https://memory.example:443/api",
            "https://user:word@memory.example/api",
        ] {
            assert_eq!(id(same), plain, "{same}");
        }
        for other in [
            "http://memory.example/api",
            "https://memory.example/API",
            "https://memory.example:8443/api",
        ] {
            assert_ne!(id(other), plain, "{other}");
        }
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
        let server = Server {
            url,
            key: None,
            known_as: None,
        };
        assert!(server.reflect("b", "q", Duration::from_secs(5)).is_err());
        // 0x16 opens a TLS handshake.
        assert_eq!(hello.join().unwrap(), 0x16);
    }

    #[test]
    fn a_key_never_shows_in_an_error() {
        let server = Server {
            url: "ftp://example".into(),
            key: Some("sk-secret".into()),
            known_as: None,
        };
        assert_eq!(server.redact("bad sk-secret here"), "bad [API key] here");
        assert!(server.reflect("b", "q", Duration::from_secs(1)).is_err());
    }
}
