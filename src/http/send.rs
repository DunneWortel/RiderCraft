//! Sending a request and reading its answer.

use std::{
    path::Path,
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, anyhow, bail};
use ureq::{
    Agent,
    http::{Method, StatusCode},
    tls::{RootCerts, TlsConfig},
};

use super::{Part, Request, Values};

const TIMEOUT: Duration = Duration::from_secs(60);
const REDIRECTS: u32 = 10;
/// More than this is not read.
const LARGEST: u64 = 64 * 1024 * 1024;
/// Set in an environment, this allows certificates that nobody trusts.
const VERIFY: &str = "SSLConfiguration.verifyHostCertificate";

/// A request with everything filled in.
#[derive(Clone, Debug, PartialEq)]
pub struct Outgoing {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub follow: bool,
    /// Whether to take any certificate.
    pub trusting: bool,
    pub timeout: Duration,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Answer {
    pub status: u16,
    /// Such as `HTTP/1.1`.
    pub version: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub time: Duration,
}

impl Answer {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(own, _)| own.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str())
    }

    /// Such as `200 OK`.
    pub fn title(&self) -> String {
        let reason = StatusCode::from_u16(self.status).ok().and_then(|status| status.canonical_reason());
        format!("{} {}", self.status, reason.unwrap_or_default()).trim_end().to_string()
    }
}

/// Fills a request in. Files are looked for from `folder`.
pub fn prepare(request: &Request, values: &Values, folder: &Path) -> Result<Outgoing> {
    if super::OTHERS.contains(&request.method.as_str()) {
        bail!("{} requests are not supported", request.method);
    }
    let fill = |text: &str| values.fill(text).map_err(|name| anyhow!("{{{{{name}}}}} has no value"));
    let mut headers = Vec::new();
    for (name, value) in &request.headers {
        headers.push((fill(name)?, fill(value)?));
    }
    let header = |name: &str| headers.iter().find(|(own, _)| own.eq_ignore_ascii_case(name)).map(|(_, value)| value.clone());
    let mut url = fill(&request.target)?;
    if url.starts_with('/') {
        let host = header("Host").context("an address without a host needs a Host header")?;
        url = format!("{host}{url}");
    }
    if !url.contains("://") {
        url = format!("http://{url}");
    }
    // This also escapes what may not stand in an address.
    let read = url::Url::parse(&url).with_context(|| format!("{url} is not an address"))?;
    if !matches!(read.scheme(), "http" | "https") {
        bail!("{}: is not supported", read.scheme());
    }
    let kind = header("Content-Type").unwrap_or_default().to_lowercase();
    let mut body = Vec::new();
    for part in &request.body {
        if !body.is_empty() {
            body.push(b'\n');
        }
        match part {
            Part::Text(text) => body.extend(fill(text)?.into_bytes()),
            Part::File { path, filled } => {
                let path = folder.join(fill(path)?);
                let bytes = std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
                match filled {
                    true => body.extend(fill(&String::from_utf8_lossy(&bytes))?.into_bytes()),
                    false => body.extend(bytes),
                }
            }
        }
    }
    let written = !request.body.is_empty() && request.body.iter().all(|part| matches!(part, Part::Text(_)));
    if kind.starts_with("multipart/") {
        body = with_returns(body);
    } else if kind.starts_with("application/x-www-form-urlencoded") && written {
        // It may be written over several lines.
        body = String::from_utf8_lossy(&body).lines().map(str::trim).collect::<String>().into_bytes();
    }
    for (name, value) in &mut headers {
        if name.eq_ignore_ascii_case("Authorization") {
            *value = authorization(value);
        }
    }
    let timeout = request.mark("timeout").and_then(|given| {
        let digits = given.trim_end_matches(char::is_alphabetic).trim_end();
        let count: u64 = digits.parse().ok()?;
        Some(match given[digits.len()..].trim() {
            "ms" => Duration::from_millis(count),
            "m" => Duration::from_secs(count.checked_mul(60)?),
            _ => Duration::from_secs(count),
        })
    });
    let trusting = values.environment.iter().rev().find(|(name, _)| name == VERIFY).is_some_and(|(_, value)| value == "false");
    Ok(Outgoing {
        method: request.method.clone(),
        url: read.to_string(),
        headers,
        body,
        follow: !request.marked("no-redirect"),
        trusting,
        timeout: timeout.unwrap_or(TIMEOUT),
    })
}

/// The parts of a form are apart by `\r\n`; bytes that already are, stay.
fn with_returns(body: Vec<u8>) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len());
    for byte in body {
        if byte == b'\n' && out.last() != Some(&b'\r') {
            out.push(b'\r');
        }
        out.push(byte);
    }
    out
}

/// `Basic name password` may be written as it is.
fn authorization(value: &str) -> String {
    let mut words = value.splitn(3, char::is_whitespace);
    match (words.next(), words.next(), words.next()) {
        (Some(basic), Some(name), Some(password)) if basic.eq_ignore_ascii_case("basic") => {
            format!("Basic {}", base64(format!("{name}:{}", password.trim()).as_bytes()))
        }
        _ => value.to_string(),
    }
}

fn base64(bytes: &[u8]) -> String {
    const SIGNS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for three in bytes.chunks(3) {
        let bits = three.iter().fold(0u32, |bits, byte| bits << 8 | u32::from(*byte)) << (8 * (3 - three.len()));
        for at in 0..4 {
            out.push(if at <= three.len() { SIGNS[(bits >> (18 - 6 * at) & 63) as usize] as char } else { '=' });
        }
    }
    out
}

/// What encrypts. The other choice is a second library that takes long to build.
#[allow(deprecated)]
pub fn ciphers() -> rustls::crypto::CryptoProvider {
    rustls::crypto::ring::default_provider()
}

/// Keeps connections and cookies between requests.
pub fn agent() -> Agent {
    let config = Agent::config_builder()
        .http_status_as_error(false)
        .allow_non_standard_methods(true)
        .max_redirects_will_error(false)
        .user_agent("RiderCraft");
    config.build().new_agent()
}

/// Sends a request and waits for its answer.
pub fn send(agent: &Agent, request: &Outgoing) -> Result<Answer> {
    let method = Method::from_bytes(request.method.as_bytes())?;
    let mut out = ureq::http::Request::builder().method(method).uri(&request.url);
    for (name, value) in &request.headers {
        // Counted anew, as the text may have changed.
        if !name.eq_ignore_ascii_case("Content-Length") {
            out = out.header(name, value);
        }
    }
    let provider = std::sync::Arc::new(ciphers());
    let tls = TlsConfig::builder()
        .unversioned_rustls_crypto_provider(provider)
        // What the computer trusts, such as the certificate for development.
        .root_certs(RootCerts::PlatformVerifier)
        .disable_verification(request.trusting)
        .build();
    let started = Instant::now();
    macro_rules! run {
        ($request:expr) => {
            agent
                .configure_request($request)
                .timeout_global(Some(request.timeout))
                .max_redirects(if request.follow { REDIRECTS } else { 0 })
                .tls_config(tls)
                .build()
        };
    }
    let mut answer = match request.body.is_empty() {
        true => agent.run(run!(out.body(())?))?,
        false => agent.run(run!(out.body(request.body.clone())?))?,
    };
    let body = answer.body_mut().with_config().limit(LARGEST).read_to_vec()?;
    let headers = answer.headers().iter();
    Ok(Answer {
        status: answer.status().as_u16(),
        version: format!("{:?}", answer.version()),
        headers: headers.map(|(name, value)| (name.to_string(), String::from_utf8_lossy(value.as_bytes()).into_owned())).collect(),
        body,
        time: started.elapsed(),
    })
}

/// A server for tests, which gives every request the next of `answers` and then
/// tells what it was asked.
#[cfg(test)]
pub fn serve(answers: Vec<String>) -> (String, std::thread::JoinHandle<Vec<String>>) {
    use std::io::{BufRead as _, BufReader, Read as _, Write as _};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let place = format!("http://{}", listener.local_addr().unwrap());
    let asked = std::thread::spawn(move || {
        let answer = |answer: String| {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream);
            let (mut text, mut length) = (String::new(), 0);
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if let Some(count) = line.to_lowercase().strip_prefix("content-length:") {
                    length = count.trim().parse().unwrap();
                }
                text.push_str(&line);
                if line.trim().is_empty() {
                    break;
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            text.push_str(&String::from_utf8_lossy(&body));
            let (head, body) = answer.split_once("\n\n").unwrap();
            let head = head.replace('\n', "\r\n");
            let whole = format!("{head}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            reader.get_mut().write_all(whole.as_bytes()).unwrap();
            text
        };
        answers.into_iter().map(answer).collect()
    });
    (place, asked)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{agent, base64, prepare, send, serve};
    use crate::http::{Values, read};

    #[test]
    fn requests_reach_the_server_as_written() {
        let answers = ["HTTP/1.1 201 Created\nX-Id: 7\nSet-Cookie: seen=yes\n\n{\"id\":7}", "HTTP/1.1 404 Not Found\n\nno"];
        let (place, asked) = serve(answers.map(String::from).to_vec());
        let text = format!(
            "@host = {place}\n### one\nPOST {{{{host}}}}/users?a=1\n    &b=2\nContent-Type: application/json\n\
             Authorization: Basic me secret\n\n{{\"name\": \"Ann\"}}\n\n### two\nDELETE {{{{host}}}}/users/7\n"
        );
        let file = read(&text);
        let values = Values { own: file.variables, ..Default::default() };
        let agent = agent();
        let ask = |at: usize| send(&agent, &prepare(&file.requests[at], &values, Path::new("")).unwrap()).unwrap();
        let first = ask(0);
        assert_eq!((first.status, first.title().as_str()), (201, "201 Created"));
        assert_eq!((first.header("x-id"), first.body.as_slice()), (Some("7"), &b"{\"id\":7}"[..]));
        // What failed on the server is an answer too.
        assert_eq!(ask(1).status, 404);
        let asked = asked.join().unwrap();
        assert!(asked[0].starts_with("POST /users?a=1&b=2 HTTP/1.1\r\n"), "{}", asked[0]);
        assert!(asked[0].contains(&base64(b"me:secret")) && asked[0].ends_with("{\"name\": \"Ann\"}"), "{}", asked[0]);
        assert!(asked[1].starts_with("DELETE /users/7 ") && asked[1].contains("seen=yes"), "{}", asked[1]);
    }

    #[test]
    fn redirects_are_followed_unless_the_request_says_no() {
        let (end, asked) = serve(vec!["HTTP/1.1 200 OK\n\nthere".into()]);
        let away = format!("HTTP/1.1 302 Found\nLocation: {end}/there\n\n");
        let (place, _first) = serve(vec![away.clone(), away]);
        let file = read(&format!("GET {place}/\n\n###\n# @no-redirect\nGET {place}/\n"));
        let ask = |at: usize| {
            send(&agent(), &prepare(&file.requests[at], &Values::default(), Path::new("")).unwrap()).unwrap()
        };
        assert_eq!((ask(0).body, ask(1).status), (b"there".to_vec(), 302));
        assert!(asked.join().unwrap()[0].starts_with("GET /there"));
    }

    #[test]
    fn bytes_are_written_in_base64() {
        let all = [&b""[..], b"a", b"ab", b"abc", b"abcd"].map(base64);
        assert_eq!(all, ["", "YQ==", "YWI=", "YWJj", "YWJjZA=="]);
    }
}
