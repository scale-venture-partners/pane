//! OAuth 2.0 for Linear: the authorization-code flow with PKCE, so no client secret is needed.
//! `pane login linear` opens the browser, catches the redirect on localhost, and stores the tokens;
//! they are refreshed on use.

use crate::linear::curl_quote;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::process::Command;

const AUTHORIZE: &str = "https://linear.app/oauth/authorize";
const TOKEN: &str = "https://api.linear.app/oauth/token";
/// Read for the lists and details, write for comments and marking issues done.
const SCOPE: &str = "read,write";
/// Refresh this many seconds before an access token expires.
const SKEW: u64 = 300;
const LOGIN_WAIT_SECS: u64 = 300;

// ----- hashing and encoding, so no crates are needed --------------------------------------------

pub fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut msg = data.to_vec();
    let bits = (data.len() as u64) * 8;
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bits.to_be_bytes());
    for block in msg.chunks(64) {
        let mut w = [0u32; 64];
        for (i, c) in block.chunks(4).enumerate() {
            w[i] = u32::from_be_bytes([c[0], c[1], c[2], c[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let mut v = h;
        for i in 0..64 {
            let s1 = v[4].rotate_right(6) ^ v[4].rotate_right(11) ^ v[4].rotate_right(25);
            let ch = (v[4] & v[5]) ^ (!v[4] & v[6]);
            let t1 = v[7]
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = v[0].rotate_right(2) ^ v[0].rotate_right(13) ^ v[0].rotate_right(22);
            let maj = (v[0] & v[1]) ^ (v[0] & v[2]) ^ (v[1] & v[2]);
            let t2 = s0.wrapping_add(maj);
            v = [
                t1.wrapping_add(t2),
                v[0],
                v[1],
                v[2],
                v[3].wrapping_add(t1),
                v[4],
                v[5],
                v[6],
            ];
        }
        for (a, b) in h.iter_mut().zip(v) {
            *a = a.wrapping_add(b);
        }
    }
    let mut out = [0u8; 32];
    for (i, x) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&x.to_be_bytes());
    }
    out
}

/// Base64 with the URL-safe alphabet and no padding.
pub fn b64url(data: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for c in data.chunks(3) {
        let n = (u32::from(c[0]) << 16)
            | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
            | u32::from(*c.get(2).unwrap_or(&0));
        out.push(A[(n >> 18) as usize & 63] as char);
        out.push(A[(n >> 12) as usize & 63] as char);
        if c.len() > 1 {
            out.push(A[(n >> 6) as usize & 63] as char);
        }
        if c.len() > 2 {
            out.push(A[n as usize & 63] as char);
        }
    }
    out
}

pub fn random_bytes(n: usize) -> Result<Vec<u8>> {
    use std::io::Read;
    let mut buf = vec![0u8; n];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut buf))
        .context("reading random bytes from /dev/urandom")?;
    Ok(buf)
}

/// Percent-encodes for a query string or form body.
pub fn pct(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn pct_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => {
                let hex = std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("");
                match u8::from_str_radix(hex, 16) {
                    Ok(v) => {
                        out.push(v);
                        i += 2;
                    }
                    Err(_) => out.push(b'%'),
                }
            }
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

// ----- the flow ----------------------------------------------------------------------------------

pub struct Pkce {
    pub verifier: String,
    pub challenge: String,
}

pub fn pkce_from(verifier: &str) -> Pkce {
    Pkce {
        verifier: verifier.to_string(),
        challenge: b64url(&sha256(verifier.as_bytes())),
    }
}

pub fn pkce() -> Result<Pkce> {
    Ok(pkce_from(&b64url(&random_bytes(32)?)))
}

pub fn redirect_uri(port: u16) -> String {
    format!("http://localhost:{port}/callback")
}

pub fn authorize_url(client_id: &str, redirect: &str, challenge: &str, state: &str) -> String {
    format!(
        "{AUTHORIZE}?response_type=code&client_id={}&redirect_uri={}&scope={}&state={}&code_challenge={}&code_challenge_method=S256",
        pct(client_id),
        pct(redirect),
        pct(SCOPE),
        pct(state),
        pct(challenge)
    )
}

/// The authorization code in a redirect request's first line, if it is the callback for `state`.
/// `Ok(None)` is any other request (a favicon, say).
pub fn parse_callback(request: &str, state: &str) -> Result<Option<String>> {
    let line = request.lines().next().unwrap_or("");
    let mut parts = line.split_whitespace();
    let (Some("GET"), Some(target)) = (parts.next(), parts.next()) else {
        return Ok(None);
    };
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    if path != "/callback" {
        return Ok(None);
    }
    let get = |k: &str| {
        query
            .split('&')
            .filter_map(|kv| kv.split_once('='))
            .find(|(key, _)| *key == k)
            .map(|(_, v)| pct_decode(v))
    };
    if let Some(e) = get("error") {
        let why = get("error_description").unwrap_or_default();
        bail!("Linear refused the sign-in: {e} {why}");
    }
    if get("state").as_deref() != Some(state) {
        bail!("the sign-in came back with the wrong state, so it was ignored");
    }
    get("code")
        .map(Some)
        .context("the sign-in came back without a code")
}

const DONE_PAGE: &str = "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nConnection: close\r\n\r\n<!doctype html><meta charset=utf-8><title>pane</title><body style=\"font:16px system-ui;margin:3em\">Signed in to Linear. You can close this tab and go back to the terminal.";
const NOT_FOUND: &str = "HTTP/1.1 404 Not Found\r\nConnection: close\r\nContent-Length: 0\r\n\r\n";

/// Waits on the listener for Linear's redirect and returns the code.
pub async fn accept_code(listener: TcpListener, state: &str) -> Result<String> {
    let wait = async {
        loop {
            let (mut sock, _) = listener.accept().await?;
            let mut buf = vec![0u8; 8192];
            let n = sock.read(&mut buf).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).into_owned();
            match parse_callback(&req, state) {
                Ok(Some(code)) => {
                    let _ = sock.write_all(DONE_PAGE.as_bytes()).await;
                    return Ok(code);
                }
                Ok(None) => {
                    let _ = sock.write_all(NOT_FOUND.as_bytes()).await;
                }
                Err(e) => {
                    let page = format!(
                        "HTTP/1.1 400 Bad Request\r\nConnection: close\r\n\r\nSign-in failed: {e}"
                    );
                    let _ = sock.write_all(page.as_bytes()).await;
                    return Err(e);
                }
            }
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(LOGIN_WAIT_SECS), wait)
        .await
        .context("timed out waiting for the browser sign-in")?
}

// ----- tokens ------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Token {
    pub access_token: String,
    pub refresh_token: Option<String>,
    /// Unix seconds.
    pub expires_at: u64,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

impl Token {
    pub fn is_fresh(&self, now: u64) -> bool {
        self.expires_at > now + SKEW
    }
}

pub fn token_path() -> PathBuf {
    crate::runner::state_dir().join("linear-token.json")
}

pub fn load_token_from(path: &Path) -> Option<Token> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// Writes the tokens readable by you only.
pub fn save_token_to(path: &Path, token: &Token) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .with_context(|| format!("writing {}", path.display()))?;
    f.write_all(serde_json::to_string(token)?.as_bytes())?;
    Ok(())
}

pub fn parse_token_response(text: &str, now: u64, previous_refresh: Option<&str>) -> Result<Token> {
    let v: serde_json::Value = serde_json::from_str(text).with_context(|| {
        format!(
            "Linear sent something that is not JSON: {}",
            text.chars().take(120).collect::<String>()
        )
    })?;
    if let Some(e) = v.get("error").and_then(|e| e.as_str()) {
        let d = v
            .get("error_description")
            .and_then(|d| d.as_str())
            .unwrap_or("");
        bail!("Linear refused the token request: {e} {d}");
    }
    let access = v
        .get("access_token")
        .and_then(|a| a.as_str())
        .context("Linear sent no access token")?
        .to_string();
    let expires_in = v
        .get("expires_in")
        .and_then(|e| e.as_u64())
        .unwrap_or(86_400);
    Ok(Token {
        access_token: access,
        refresh_token: v
            .get("refresh_token")
            .and_then(|r| r.as_str())
            .or(previous_refresh)
            .map(str::to_string),
        expires_at: now + expires_in,
    })
}

async fn form_post(fields: &[(&str, &str)]) -> Result<String> {
    let body = fields
        .iter()
        .map(|(k, v)| format!("{}={}", pct(k), pct(v)))
        .collect::<Vec<_>>()
        .join("&");
    let config = format!(
        "url = {}\nheader = \"Content-Type: application/x-www-form-urlencoded\"\nrequest = \"POST\"\ndata-binary = {}\nsilent\nshow-error\nmax-time = 30\n",
        curl_quote(TOKEN),
        curl_quote(&body)
    );
    let mut child = Command::new("curl")
        .args(["--config", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("starting curl (is it installed?)")?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(config.as_bytes()).await?;
    }
    let out = child.wait_with_output().await?;
    if !out.status.success() {
        bail!(
            "Linear token request failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

pub async fn exchange(
    client_id: &str,
    code: &str,
    verifier: &str,
    redirect: &str,
) -> Result<Token> {
    let text = form_post(&[
        ("grant_type", "authorization_code"),
        ("code", code),
        ("redirect_uri", redirect),
        ("client_id", client_id),
        ("code_verifier", verifier),
    ])
    .await?;
    parse_token_response(&text, now(), None)
}

async fn refresh(client_id: &str, token: &Token) -> Result<Token> {
    let refresh_token = token
        .refresh_token
        .as_deref()
        .context("the stored Linear sign-in has no refresh token: run `pane login linear` again")?;
    let text = form_post(&[
        ("grant_type", "refresh_token"),
        ("refresh_token", refresh_token),
        ("client_id", client_id),
    ])
    .await?;
    parse_token_response(&text, now(), Some(refresh_token))
}

/// Refreshing replaces the refresh token, so two refreshes at once would invalidate each other.
static REFRESH_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// A usable access token from the stored sign-in, refreshed first when it is about to expire.
/// `Ok(None)` when pane is not signed in.
pub async fn access_token(client_id: Option<&str>) -> Result<Option<String>> {
    let _guard = REFRESH_LOCK.lock().await;
    let path = token_path();
    let Some(token) = load_token_from(&path) else {
        return Ok(None);
    };
    if token.is_fresh(now()) {
        return Ok(Some(token.access_token));
    }
    let Some(client_id) = client_id else {
        bail!("the Linear sign-in expired and linear.oauth_client_id is not set to renew it");
    };
    let fresh = refresh(client_id, &token)
        .await
        .context("renewing the Linear sign-in failed: run `pane login linear` again")?;
    save_token_to(&path, &fresh)?;
    Ok(Some(fresh.access_token))
}

/// `pane login linear`: browser sign-in with PKCE, then stores the tokens.
pub async fn login(client_id: &str, port: u16) -> Result<()> {
    let pk = pkce()?;
    let state = b64url(&random_bytes(16)?);
    let redirect = redirect_uri(port);
    let listener = TcpListener::bind(("127.0.0.1", port))
        .await
        .with_context(|| format!("port {port} is busy: set linear.oauth_port and the same callback URL in your Linear app"))?;
    let url = authorize_url(client_id, &redirect, &pk.challenge, &state);
    println!("Opening Linear to sign in. If your browser does not open, visit:\n\n{url}\n");
    let _ = crate::app::open_url(&url);
    let code = accept_code(listener, &state).await?;
    let token = exchange(client_id, &code, &pk.verifier, &redirect).await?;
    save_token_to(&token_path(), &token)?;
    println!(
        "Signed in to Linear. The tokens are in {}",
        token_path().display()
    );
    Ok(())
}

pub fn logout() -> Result<bool> {
    match std::fs::remove_file(token_path()) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    #[test]
    fn sha256_matches_the_standard_vectors() {
        assert_eq!(
            hex(&sha256(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hex(&sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hex(&sha256(
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
            )),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1",
            "a message that spans two blocks"
        );
    }

    #[test]
    fn base64url_has_no_padding_and_uses_the_url_alphabet() {
        assert_eq!(b64url(b""), "");
        assert_eq!(b64url(b"f"), "Zg");
        assert_eq!(b64url(b"fo"), "Zm8");
        assert_eq!(b64url(b"foo"), "Zm9v");
        assert_eq!(b64url(&[0xfb, 0xff]), "-_8");
    }

    #[test]
    fn the_challenge_matches_rfc_7636s_example() {
        let p = pkce_from("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk");
        assert_eq!(p.challenge, "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
        let fresh = pkce().unwrap();
        assert!(
            fresh.verifier.len() >= 43,
            "RFC 7636 asks for at least 43 characters"
        );
        assert_ne!(fresh.verifier, pkce().unwrap().verifier);
    }

    #[test]
    fn the_authorize_url_carries_pkce_state_scope_and_an_encoded_redirect() {
        let u = authorize_url("cid", &redirect_uri(47813), "chal", "st&te");
        assert!(
            u.starts_with("https://linear.app/oauth/authorize?response_type=code&client_id=cid")
        );
        assert!(u.contains("redirect_uri=http%3A%2F%2Flocalhost%3A47813%2Fcallback"));
        assert!(u.contains("scope=read%2Cwrite"));
        assert!(u.contains("state=st%26te"));
        assert!(u.contains("code_challenge=chal&code_challenge_method=S256"));
    }

    #[test]
    fn the_callback_gives_its_code_and_rejects_a_wrong_state_or_an_error() {
        let ok = "GET /callback?code=abc%2B1&state=xyz HTTP/1.1\r\nHost: localhost\r\n\r\n";
        assert_eq!(parse_callback(ok, "xyz").unwrap().as_deref(), Some("abc+1"));
        assert!(parse_callback(ok, "other").is_err(), "a forged state");
        assert_eq!(
            parse_callback("GET /favicon.ico HTTP/1.1", "xyz").unwrap(),
            None
        );
        assert_eq!(
            parse_callback("POST /callback?code=a&state=xyz HTTP/1.1", "xyz").unwrap(),
            None
        );
        let denied =
            "GET /callback?error=access_denied&error_description=No+thanks&state=xyz HTTP/1.1";
        let e = parse_callback(denied, "xyz").unwrap_err().to_string();
        assert!(
            e.contains("access_denied") && e.contains("No thanks"),
            "{e}"
        );
        assert!(
            parse_callback("GET /callback?state=xyz HTTP/1.1", "xyz").is_err(),
            "no code"
        );
    }

    #[test]
    fn percent_encoding_round_trips() {
        let s = "a b&c=d/é~-_.";
        assert_eq!(pct_decode(&pct(s)), s);
        assert_eq!(pct("a b"), "a%20b");
        assert_eq!(pct_decode("100%"), "100%", "a stray percent is kept");
    }

    #[test]
    fn token_responses_set_the_expiry_and_keep_the_old_refresh_token_when_none_is_sent() {
        let t = parse_token_response(
            r#"{"access_token":"a1","token_type":"Bearer","expires_in":86399,"refresh_token":"r1"}"#,
            1000,
            None,
        )
        .unwrap();
        assert_eq!(
            (
                t.access_token.as_str(),
                t.refresh_token.as_deref(),
                t.expires_at
            ),
            ("a1", Some("r1"), 87399)
        );
        let kept = parse_token_response(r#"{"access_token":"a2","expires_in":60}"#, 0, Some("old"))
            .unwrap();
        assert_eq!(kept.refresh_token.as_deref(), Some("old"));
        let e = parse_token_response(
            r#"{"error":"invalid_grant","error_description":"expired"}"#,
            0,
            None,
        );
        assert!(e.unwrap_err().to_string().contains("invalid_grant"));
        assert!(parse_token_response("<html>", 0, None).is_err());
        assert!(parse_token_response("{}", 0, None).is_err());
    }

    #[test]
    fn a_token_is_renewed_shortly_before_it_expires() {
        let t = Token {
            access_token: "a".into(),
            refresh_token: None,
            expires_at: 10_000,
        };
        assert!(t.is_fresh(9_000));
        assert!(!t.is_fresh(9_800), "inside the renewal margin");
        assert!(!t.is_fresh(11_000));
    }

    #[test]
    fn tokens_are_stored_readable_by_you_only_and_read_back() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("pane-oauth-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("t.json");
        let t = Token {
            access_token: "secret".into(),
            refresh_token: Some("r".into()),
            expires_at: 5,
        };
        save_token_to(&path, &t).unwrap();
        assert_eq!(load_token_from(&path), Some(t.clone()));
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        save_token_to(&path, &Token { expires_at: 9, ..t }).unwrap();
        assert_eq!(
            load_token_from(&path).unwrap().expires_at,
            9,
            "overwritten, not appended"
        );
        assert_eq!(load_token_from(&dir.join("missing.json")), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn the_local_listener_returns_the_code_and_ignores_other_requests() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(accept_code(listener, "st"));
        let get = |path: String| async move {
            let mut s = tokio::net::TcpStream::connect(("127.0.0.1", port))
                .await
                .unwrap();
            s.write_all(format!("GET {path} HTTP/1.1\r\nHost: x\r\n\r\n").as_bytes())
                .await
                .unwrap();
            let mut out = String::new();
            let _ = s.read_to_string(&mut out).await;
            out
        };
        assert!(get("/favicon.ico".into()).await.starts_with("HTTP/1.1 404"));
        let page = get("/callback?code=the-code&state=st".into()).await;
        assert!(page.contains("Signed in to Linear"));
        assert_eq!(server.await.unwrap().unwrap(), "the-code");
    }

    #[tokio::test]
    async fn a_forged_callback_fails_the_login() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(accept_code(listener, "good"));
        let mut s = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        s.write_all(b"GET /callback?code=x&state=bad HTTP/1.1\r\n\r\n")
            .await
            .unwrap();
        let mut out = String::new();
        let _ = s.read_to_string(&mut out).await;
        assert!(out.starts_with("HTTP/1.1 400"));
        assert!(server.await.unwrap().is_err());
    }
}
