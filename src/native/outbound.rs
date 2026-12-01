//! Minimal outbound clients used by admin actions: SMTP (`config/testSendMail`, `mail/template/test`)
//! and HTTPS GET (`config/setTelegramWebhook`). No external crates beyond tokio-rustls/webpki-roots.
//!
//! Safety rules: plaintext transport (SMTP without TLS, `http://`) is only allowed to loopback
//! hosts, which is what the local test fixtures use; every operation has a hard timeout and a
//! response size cap; secrets are resolved from `env:SEVENBOARD_*` / `file:/abs` references at use
//! time and never appear in errors (errors are short static codes).
use super::*;
use std::{net::IpAddr, time::Duration};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::{TlsConnector, rustls};

const IO_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_REPLY: usize = 1 << 20;

trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

/// `env:SEVENBOARD_*` (uppercase) or `file:/absolute/path`, resolved at use time.
pub(crate) fn valid_system_secret_ref(reference: &str) -> bool {
    match reference.split_once(':') {
        Some(("env", name)) => {
            name.starts_with("SEVENBOARD_")
                && name.len() <= 96
                && name
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        }
        Some(("file", path)) => path.len() <= 512 && std::path::Path::new(path).is_absolute(),
        _ => false,
    }
}
pub(crate) fn resolve_system_secret(reference: &str) -> Option<String> {
    if !valid_system_secret_ref(reference) {
        return None;
    }
    let value = match reference.split_once(':')? {
        ("env", name) => env::var(name).ok()?,
        (_, path) => {
            if std::fs::metadata(path).ok()?.len() > 4096 {
                return None;
            }
            std::fs::read_to_string(path).ok()?
        }
    };
    let value = value.trim().to_owned();
    (!value.is_empty()).then_some(value)
}

pub(crate) fn is_loopback_host(host: &str) -> bool {
    let host = host.trim_start_matches('[').trim_end_matches(']');
    host.eq_ignore_ascii_case("localhost")
        || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

fn tls_connector() -> TlsConnector {
    let roots = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .expect("ring provider supports default TLS versions")
    .with_root_certificates(roots)
    .with_no_client_auth();
    TlsConnector::from(Arc::new(config))
}

async fn tls_wrap<S: AsyncRead + AsyncWrite + Unpin + Send + 'static>(
    host: &str,
    stream: S,
) -> Result<Box<dyn Io>, &'static str> {
    let name =
        rustls::pki_types::ServerName::try_from(host.to_owned()).map_err(|_| "tls_host_invalid")?;
    let tls = tokio::time::timeout(IO_TIMEOUT, tls_connector().connect(name, stream))
        .await
        .map_err(|_| "tls_timeout")?
        .map_err(|_| "tls_handshake_failed")?;
    Ok(Box::new(tls))
}

async fn connect(host: &str, port: u16) -> Result<TcpStream, &'static str> {
    tokio::time::timeout(IO_TIMEOUT, TcpStream::connect((host, port)))
        .await
        .map_err(|_| "connect_timeout")?
        .map_err(|_| "connect_failed")
}

pub(crate) fn base64(input: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let n = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(T[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[derive(Debug, Clone, Default)]
pub(crate) struct SmtpConfig {
    pub host: String,
    pub port: u16,
    /// `ssl` = implicit TLS, `tls` = STARTTLS (Laravel semantics), empty = plaintext (loopback only).
    pub encryption: String,
    pub username: Option<String>,
    pub password: Option<String>,
    pub from: String,
    pub from_name: String,
}

fn clean_address(value: &str) -> Option<&str> {
    let ok = value.len() <= 254
        && value.contains('@')
        && !value
            .bytes()
            .any(|b| b.is_ascii_control() || b == b'<' || b == b'>' || b == b' ');
    ok.then_some(value)
}

async fn smtp_reply(io: &mut Box<dyn Io>) -> Result<u16, &'static str> {
    let mut buf = Vec::new();
    loop {
        let mut chunk = [0u8; 1024];
        let n = tokio::time::timeout(IO_TIMEOUT, io.read(&mut chunk))
            .await
            .map_err(|_| "smtp_timeout")?
            .map_err(|_| "smtp_io")?;
        if n == 0 {
            return Err("smtp_closed");
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.len() > 64 * 1024 {
            return Err("smtp_reply_too_large");
        }
        if buf.ends_with(b"\r\n") {
            let text = String::from_utf8_lossy(&buf);
            let last = text.trim_end().rsplit("\r\n").next().unwrap_or_default();
            if last.len() >= 3 && last.as_bytes().get(3) != Some(&b'-') {
                return last[..3].parse().map_err(|_| "smtp_reply_invalid");
            }
        }
    }
}

async fn smtp_cmd(
    io: &mut Box<dyn Io>,
    line: &str,
    expect: u16,
    code: &'static str,
) -> Result<(), &'static str> {
    tokio::time::timeout(IO_TIMEOUT, io.write_all(format!("{line}\r\n").as_bytes()))
        .await
        .map_err(|_| "smtp_timeout")?
        .map_err(|_| "smtp_io")?;
    if smtp_reply(io).await? / 100 == expect / 100 {
        Ok(())
    } else {
        Err(code)
    }
}

/// Sends one HTML message. Returns a short static error code on failure.
pub(crate) async fn smtp_send(
    cfg: &SmtpConfig,
    to: &str,
    subject: &str,
    html: &str,
) -> Result<(), &'static str> {
    let to = clean_address(to).ok_or("smtp_recipient_invalid")?;
    let from = clean_address(&cfg.from).ok_or("smtp_from_invalid")?;
    if cfg.host.is_empty() || cfg.host.len() > 253 || cfg.port == 0 {
        return Err("smtp_host_invalid");
    }
    let tls = matches!(cfg.encryption.as_str(), "ssl" | "tls");
    if !tls && !is_loopback_host(&cfg.host) {
        return Err("smtp_plaintext_refused");
    }
    let tcp = connect(&cfg.host, cfg.port).await?;
    let mut io: Box<dyn Io> = if cfg.encryption == "ssl" {
        tls_wrap(&cfg.host, tcp).await?
    } else {
        Box::new(tcp)
    };
    if smtp_reply(&mut io).await? != 220 {
        return Err("smtp_greeting_rejected");
    }
    smtp_cmd(&mut io, "EHLO sevenboard.local", 250, "smtp_ehlo_rejected").await?;
    if cfg.encryption == "tls" {
        smtp_cmd(&mut io, "STARTTLS", 220, "smtp_starttls_rejected").await?;
        io = tls_wrap(&cfg.host, io).await?;
        smtp_cmd(&mut io, "EHLO sevenboard.local", 250, "smtp_ehlo_rejected").await?;
    }
    if let Some(user) = cfg.username.as_deref().filter(|u| !u.is_empty()) {
        let pass = cfg.password.as_deref().unwrap_or_default();
        let token = base64(format!("\0{user}\0{pass}").as_bytes());
        smtp_cmd(
            &mut io,
            &format!("AUTH PLAIN {token}"),
            235,
            "smtp_auth_failed",
        )
        .await?;
    }
    smtp_cmd(
        &mut io,
        &format!("MAIL FROM:<{from}>"),
        250,
        "smtp_from_rejected",
    )
    .await?;
    smtp_cmd(
        &mut io,
        &format!("RCPT TO:<{to}>"),
        250,
        "smtp_recipient_rejected",
    )
    .await?;
    smtp_cmd(&mut io, "DATA", 354, "smtp_data_rejected").await?;
    let name = cfg.from_name.replace(['\r', '\n', '"'], "");
    let mut body = String::new();
    for line in html.replace("\r\n", "\n").split('\n') {
        if line.starts_with('.') {
            body.push('.');
        }
        body.push_str(line);
        body.push_str("\r\n");
    }
    let message = format!(
        "From: =?UTF-8?B?{}?= <{from}>\r\nTo: <{to}>\r\nSubject: =?UTF-8?B?{}?=\r\nMIME-Version: 1.0\r\nContent-Type: text/html; charset=UTF-8\r\nContent-Transfer-Encoding: 8bit\r\n\r\n{body}.",
        base64(name.as_bytes()),
        base64(subject.replace(['\r', '\n'], " ").as_bytes()),
    );
    smtp_cmd(&mut io, &message, 250, "smtp_message_rejected").await?;
    let _ = smtp_cmd(&mut io, "QUIT", 221, "smtp_quit").await;
    Ok(())
}

/// GET `url` and return `(status, body)`. `https` always; `http` only to loopback (test fixtures).
/// The URL is never included in errors because it may carry a bot token.
pub(crate) async fn http_get(url: &str) -> Result<(u16, Vec<u8>), &'static str> {
    http_get_inner(url, None).await
}

/// Authenticated GET uses the same TLS/parser/size limits and never follows redirects.
/// The caller must restrict the origin before providing a credential.
pub(crate) async fn http_get_bearer(
    url: &str,
    token: &str,
) -> Result<(u16, Vec<u8>), &'static str> {
    if token.is_empty() || !token.bytes().all(|b| b.is_ascii_graphic()) {
        return Err("http_auth_invalid");
    }
    http_get_inner(url, Some(token)).await
}

async fn http_get_inner(url: &str, token: Option<&str>) -> Result<(u16, Vec<u8>), &'static str> {
    let parsed = url::Url::parse(url).map_err(|_| "url_invalid")?;
    let host = parsed.host_str().ok_or("url_invalid")?.to_owned();
    let secure = match parsed.scheme() {
        "https" => true,
        "http" if is_loopback_host(&host) => false,
        _ => return Err("url_scheme_refused"),
    };
    let port = parsed.port_or_known_default().ok_or("url_invalid")?;
    let connect_host = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_owned();
    let tcp = connect(&connect_host, port).await?;
    let mut io: Box<dyn Io> = if secure {
        tls_wrap(&connect_host, tcp).await?
    } else {
        Box::new(tcp)
    };
    let mut target = parsed.path().to_owned();
    if let Some(q) = parsed.query() {
        target.push('?');
        target.push_str(q);
    }
    let auth = token
        .map(|value| format!("Authorization: Bearer {value}\r\n"))
        .unwrap_or_default();
    let request = format!(
        "GET {target} HTTP/1.1\r\nHost: {host}\r\n{auth}Accept: application/json\r\nUser-Agent: 7Board\r\nConnection: close\r\n\r\n"
    );
    tokio::time::timeout(IO_TIMEOUT, io.write_all(request.as_bytes()))
        .await
        .map_err(|_| "http_timeout")?
        .map_err(|_| "http_io")?;
    let mut raw = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let n = match tokio::time::timeout(IO_TIMEOUT, io.read(&mut chunk)).await {
            Ok(Ok(n)) => n,
            Ok(Err(_)) if !raw.is_empty() => 0,
            Ok(Err(_)) => return Err("http_io"),
            Err(_) => return Err("http_timeout"),
        };
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&chunk[..n]);
        if raw.len() > MAX_REPLY {
            return Err("http_reply_too_large");
        }
    }
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or("http_reply_invalid")?;
    let head = String::from_utf8_lossy(&raw[..split]).to_string();
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or("http_reply_invalid")?;
    let mut body = raw[split + 4..].to_vec();
    if head
        .to_ascii_lowercase()
        .contains("transfer-encoding: chunked")
    {
        body = dechunk(&body).ok_or("http_reply_invalid")?;
    }
    Ok((status, body))
}

fn dechunk(mut input: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let line_end = input.windows(2).position(|w| w == b"\r\n")?;
        let size_text = std::str::from_utf8(&input[..line_end]).ok()?;
        let size = usize::from_str_radix(size_text.split(';').next()?.trim(), 16).ok()?;
        input = &input[line_end + 2..];
        if size == 0 {
            return Some(out);
        }
        out.extend_from_slice(input.get(..size)?);
        input = input.get(size + 2..)?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_and_secret_refs() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
        assert!(valid_system_secret_ref("env:SEVENBOARD_SMTP_PASS"));
        assert!(!valid_system_secret_ref("env:PATH"));
        assert!(!valid_system_secret_ref("file:relative"));
        assert!(
            is_loopback_host("127.0.0.1")
                && is_loopback_host("[::1]")
                && !is_loopback_host("example.com")
        );
        assert_eq!(dechunk(b"3\r\nabc\r\n0\r\n\r\n").unwrap(), b"abc");
    }

    #[tokio::test]
    async fn plaintext_to_remote_hosts_is_refused() {
        let cfg = SmtpConfig {
            host: "smtp.example.com".into(),
            port: 25,
            from: "a@example.com".into(),
            ..Default::default()
        };
        assert_eq!(
            smtp_send(&cfg, "b@example.com", "s", "x").await,
            Err("smtp_plaintext_refused")
        );
        assert_eq!(
            http_get("http://example.com/x").await,
            Err("url_scheme_refused")
        );
    }
}
