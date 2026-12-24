//! Loopback forward proxy that puts headless Chrome behind RB's SSRF boundary.
//!
//! Chrome resolves DNS and follows redirects, iframes and subresources on its
//! own, so validating the page URL is not enough: a public page can embed an
//! internal one and a screenshot would show it. Every Chrome connection goes
//! through here instead. The proxy resolves the host, screens the addresses
//! with the same block-list as [`crate::fetch`], and dials only what passed, so
//! there is no second DNS lookup to rebind.

use std::net::SocketAddr;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use tokio::io::{AsyncReadExt, AsyncWriteExt, copy, copy_bidirectional};
use tokio::net::{TcpListener, TcpStream, lookup_host};
use tokio::task::{JoinHandle, JoinSet};
use url::{Host, Position, Url};

use crate::fetch::screen_resolved_addrs;

const MAX_HEAD_BYTES: usize = 64 * 1024;

/// Runs until dropped; dropping it also closes every open tunnel.
pub(crate) struct ScreeningProxy {
    addr: SocketAddr,
    task: JoinHandle<()>,
}

impl ScreeningProxy {
    pub(crate) async fn start(allow_local: bool) -> Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .context("binding the screening proxy")?;
        let addr = listener.local_addr()?;
        let task = tokio::spawn(async move {
            let mut tunnels = JoinSet::new();
            loop {
                tokio::select! {
                    accepted = listener.accept() => match accepted {
                        Ok((client, _)) => {
                            // A refused or failed target just closes the
                            // connection; Chrome reports it as a network error.
                            tunnels.spawn(async move {
                                let _ = relay(client, allow_local).await;
                            });
                        }
                        Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
                    },
                    Some(_) = tunnels.join_next() => {}
                }
            }
        });
        Ok(Self { addr, task })
    }

    pub(crate) fn addr(&self) -> SocketAddr {
        self.addr
    }
}

impl Drop for ScreeningProxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn relay(mut client: TcpStream, allow_local: bool) -> Result<()> {
    let mut buf = Vec::with_capacity(4096);
    let head_len = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
        if buf.len() >= MAX_HEAD_BYTES {
            bail!("proxy request head too large");
        }
        if client.read_buf(&mut buf).await? == 0 {
            bail!("client closed before sending a request");
        }
    };

    let request = parse_head(&buf[..head_len])?;
    let mut upstream = connect_screened(&request.target, allow_local).await?;
    let Some(forward) = request.forward else {
        client
            .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
            .await?;
        upstream.write_all(&buf[head_len..]).await?;
        copy_bidirectional(&mut client, &mut upstream).await?;
        return Ok(());
    };

    upstream.write_all(&forward.head).await?;
    let early = &buf[head_len..];
    let early = &early[..early.len().min(forward.body_len as usize)];
    upstream.write_all(early).await?;
    let (from_client, mut to_client) = client.split();
    let (mut from_upstream, mut to_upstream) = upstream.split();
    let mut body = from_client.take(forward.body_len - early.len() as u64);
    let exchange = async {
        copy(&mut body, &mut to_upstream).await?;
        // More bytes mean a second request, possibly for another host. End the
        // connection so Chrome sends it on a new one, where it is screened.
        body.into_inner().read_u8().await
    };
    tokio::select! {
        done = copy(&mut from_upstream, &mut to_client) => { done?; }
        _ = exchange => {}
    }
    Ok(())
}

struct ProxyRequest {
    target: Url,
    /// `None` for a `CONNECT` tunnel.
    forward: Option<Forward>,
}

/// One plain-HTTP request to pass on.
struct Forward {
    head: Vec<u8>,
    body_len: u64,
}

fn parse_head(head: &[u8]) -> Result<ProxyRequest> {
    let mut lines = head
        .split(|b| *b == b'\n')
        .map(|l| l.strip_suffix(b"\r").unwrap_or(l));
    let request_line = std::str::from_utf8(lines.next().unwrap_or_default())?;
    let mut parts = request_line.split(' ');
    let (Some(method), Some(target), Some(version)) = (parts.next(), parts.next(), parts.next())
    else {
        bail!("malformed proxy request line");
    };

    if method == "CONNECT" {
        return Ok(ProxyRequest {
            target: Url::parse(&format!("https://{target}"))?,
            forward: None,
        });
    }

    let target = Url::parse(target)?;
    if target.scheme() != "http" {
        bail!("only absolute http:// requests can be forwarded");
    }
    let path = &target[Position::BeforePath..Position::AfterQuery];
    let mut out = format!("{method} {path} {version}\r\n").into_bytes();
    let mut body_len = 0;
    for line in lines.filter(|l| !l.is_empty()) {
        let colon = line.iter().position(|b| *b == b':');
        let (name, value) = line.split_at(colon.context("malformed proxy header")?);
        if name.eq_ignore_ascii_case(b"transfer-encoding") {
            bail!("chunked request bodies are not supported");
        }
        if name.eq_ignore_ascii_case(b"content-length") {
            body_len = std::str::from_utf8(&value[1..])?.trim().parse()?;
        }
        if name.eq_ignore_ascii_case(b"connection")
            || name.eq_ignore_ascii_case(b"proxy-connection")
        {
            continue;
        }
        out.extend_from_slice(line);
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b"Connection: close\r\n\r\n");
    Ok(ProxyRequest {
        target,
        forward: Some(Forward {
            head: out,
            body_len,
        }),
    })
}

async fn connect_screened(target: &Url, allow_local: bool) -> Result<TcpStream> {
    let host = match target.host().context("proxy target has no host")? {
        Host::Domain(d) => d.to_string(),
        Host::Ipv4(ip) => ip.to_string(),
        Host::Ipv6(ip) => ip.to_string(),
    };
    let port = target
        .port_or_known_default()
        .context("proxy target has no port")?;
    let resolved = lookup_host((host.as_str(), port)).await?;
    let safe = screen_resolved_addrs(&host, resolved, allow_local)?;
    Ok(TcpStream::connect(&safe[..]).await?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    async fn exchange(proxy: &ScreeningProxy, request: String) -> String {
        let mut conn = TcpStream::connect(proxy.addr()).await.unwrap();
        conn.write_all(request.as_bytes()).await.unwrap();
        let mut out = Vec::new();
        // A refused target may surface as a reset instead of a clean EOF.
        let _ = conn.read_to_end(&mut out).await;
        String::from_utf8_lossy(&out).into_owned()
    }

    async fn upstream() -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/page"))
            .and(query_param("q", "1"))
            .respond_with(ResponseTemplate::new(200).set_body_string("internal secret"))
            .mount(&server)
            .await;
        server
    }

    #[tokio::test]
    async fn internal_targets_are_never_contacted() {
        let server = upstream().await;
        let proxy = ScreeningProxy::start(false).await.unwrap();
        let port = server.address().port();
        for host in ["127.0.0.1", "localhost", "[::ffff:127.0.0.1]"] {
            let get = format!("GET http://{host}:{port}/page?q=1 HTTP/1.1\r\nHost: {host}\r\n\r\n");
            assert_eq!(exchange(&proxy, get).await, "", "GET via {host}");
            let connect = format!("CONNECT {host}:{port} HTTP/1.1\r\nHost: {host}\r\n\r\n");
            assert_eq!(exchange(&proxy, connect).await, "", "CONNECT via {host}");
        }
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn allow_local_frees_loopback_but_not_metadata() {
        let server = upstream().await;
        let proxy = ScreeningProxy::start(true).await.unwrap();
        let addr = server.address();

        let get = format!(
            "GET http://{addr}/page?q=1 HTTP/1.1\r\nHost: {addr}\r\nProxy-Connection: keep-alive\r\n\r\n"
        );
        let reply = exchange(&proxy, get).await;
        assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
        assert!(reply.ends_with("internal secret"), "{reply}");
        let seen = &server.received_requests().await.unwrap()[0];
        assert!(!seen.headers.contains_key("proxy-connection"));

        let metadata = Url::parse("http://169.254.169.254/").unwrap();
        let err = connect_screened(&metadata, true).await.unwrap_err();
        assert!(err.to_string().contains("refusing to connect"), "{err}");
    }

    /// An origin that ignores `Connection: close` must not receive the next
    /// request, which may be meant for an internal host.
    #[test]
    fn a_header_without_a_colon_is_refused() {
        let head = b"GET http://example.com/ HTTP/1.1\r\nContent-Length\r\n\r\n";
        assert!(parse_head(head).is_err());
    }

    #[tokio::test]
    async fn a_connection_carries_only_one_request() {
        let origin = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = origin.local_addr().unwrap();
        let received = tokio::spawn(async move {
            let (mut conn, _) = origin.accept().await.unwrap();
            let mut seen = vec![0; 4096];
            let n = conn.read(&mut seen).await.unwrap();
            seen.truncate(n);
            conn.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
                .await
                .unwrap();
            let _ = conn.read_to_end(&mut seen).await;
            String::from_utf8(seen).unwrap()
        });

        let proxy = ScreeningProxy::start(true).await.unwrap();
        let mut client = TcpStream::connect(proxy.addr()).await.unwrap();
        let first = format!("POST http://{addr}/ HTTP/1.1\r\nContent-Length: 4\r\n\r\nbody");
        client.write_all(first.as_bytes()).await.unwrap();
        let mut reply = [0; 40];
        client.read_exact(&mut reply).await.unwrap();
        assert!(reply.ends_with(b"ok"));

        let second = b"GET http://10.0.0.1/admin HTTP/1.1\r\n\r\n";
        client.write_all(second).await.unwrap();
        let received = received.await.unwrap();
        assert!(received.ends_with("body"), "{received}");
    }

    #[tokio::test]
    async fn connect_tunnels_bytes_both_ways() {
        let server = upstream().await;
        let proxy = ScreeningProxy::start(true).await.unwrap();
        let addr = server.address();
        let request = format!(
            "CONNECT {addr} HTTP/1.1\r\n\r\nGET /page?q=1 HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"
        );
        let reply = exchange(&proxy, request).await;
        assert!(reply.starts_with("HTTP/1.1 200 Connection established\r\n\r\n"));
        assert!(reply.ends_with("internal secret"), "{reply}");
    }
}
