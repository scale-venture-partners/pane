//! JSON over HTTPS through curl. The credential and body travel on curl's stdin, so neither
//! appears in the process list.

use anyhow::{bail, Context, Result};
use std::process::Stdio;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

/// A curl config that posts `body` to `url` with `authorization` as the `Authorization` header,
/// escaped for curl's quoted-string syntax.
pub fn curl_config(url: &str, authorization: &str, body: &str) -> String {
    let q = |s: &str| {
        let mut out = String::from("\"");
        for c in s.chars() {
            match c {
                '\\' => out.push_str("\\\\"),
                '"' => out.push_str("\\\""),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                c => out.push(c),
            }
        }
        out.push('"');
        out
    };
    format!(
        "url = {}\nheader = {}\nheader = \"Content-Type: application/json\"\nrequest = \"POST\"\ndata-binary = {}\nsilent\nshow-error\nmax-time = 30\n",
        q(url),
        q(&format!("Authorization: {authorization}")),
        q(body)
    )
}

/// Posts `body` and returns the response text. `what` names the service in errors.
pub async fn post_json(what: &str, url: &str, authorization: &str, body: &str) -> Result<String> {
    let mut child = Command::new("curl")
        .args(["--config", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("starting curl (is it installed?)")?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(curl_config(url, authorization, body).as_bytes())
            .await?;
    }
    let out = child.wait_with_output().await?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        bail!("{what} request failed: {}", err.trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_curl_config_escapes_the_body_and_keeps_the_key_out_of_arguments() {
        let c = curl_config(
            "https://api.example.com/x",
            "lin_key",
            "{\"q\":\"a \\\"b\\\"\\nc\"}",
        );
        assert!(c.contains("header = \"Authorization: lin_key\""));
        assert!(
            c.contains(r#"data-binary = "{\"q\":\"a \\\"b\\\"\\nc\"}""#),
            "{c}"
        );
        assert!(c.contains("url = \"https://api.example.com/x\""));
        assert!(!c.contains('\r'));
    }
}
