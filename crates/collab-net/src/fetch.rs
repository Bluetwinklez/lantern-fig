// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
//! Reading a web page or picture for a board's link card ([`NetRequest::Web`]): `http` and
//! `https` only, a few seconds at most, a few redirects, and at most [`MAX_WEB_BYTES`] of body
//! (after decompression). Requests are sent without cookies or credentials.
//! A plugin's request ([`NetRequest::Http`]) is the same, but `https` only and with no redirects
//! followed (the plugin gets the redirect and may ask for its target, which is checked again).
//! Both use the public-address resolver without a proxy, so each connection, including those
//! made while following redirects, refuses addresses on this machine or the local network.
//!
//! [`NetRequest::Web`]: lantern_fig_engine::live::NetRequest::Web
//! [`NetRequest::Http`]: lantern_fig_engine::live::NetRequest::Http

use std::io::Read;
use std::net::IpAddr;
use std::time::Duration;

use lantern_fig_engine::live::{HttpResponse, MAX_WEB_BYTES, WebPage};
use ureq::ResponseExt;
use ureq::unversioned::{resolver::Resolver, transport::DefaultConnector};

/// Read `url` (see the module docs).
pub(crate) fn web(url: &str) -> Result<WebPage, String> {
    let scheme = url.split_once("://").map(|(s, _)| s.to_ascii_lowercase());
    if !matches!(scheme.as_deref(), Some("http" | "https")) {
        return Err("only http and https addresses have previews".into());
    }
    let agent = preview_agent(PublicOnly::default());
    let mut resp = agent.get(url).call().map_err(|e| format!("couldn't reach {}: {e}", host(url)))?;
    let final_url = resp.get_uri().to_string();
    let content_type = header(&resp, "content-type");
    let mut body = Vec::new();
    resp.body_mut().with_config().reader().take(MAX_WEB_BYTES as u64).read_to_end(&mut body).map_err(|e| e.to_string())?;
    Ok(WebPage { url: final_url, content_type, body })
}

fn preview_agent(resolver: impl Resolver + 'static) -> ureq::Agent {
    let config = config(ureq::Agent::config_builder().max_redirects(5).proxy(None).user_agent(concat!(
        "Lantern Fig/",
        env!("CARGO_PKG_VERSION"),
        " (link preview)"
    )));
    // Use the same resolver for the original request and every redirect connection.
    ureq::Agent::with_parts(config, DefaultConnector::new(), resolver)
}

/// A plugin's `GET` or `HEAD` request to `url` (see the module docs); the engine has checked both
/// against the plugin's manifest. A body over [`MAX_WEB_BYTES`] fails rather than arriving cut.
pub(crate) fn http(url: &str, method: &str) -> Result<HttpResponse, String> {
    let config = config(ureq::Agent::config_builder().https_only(true).max_redirects(0).http_status_as_error(false).proxy(None).user_agent(concat!(
        "Lantern Fig/",
        env!("CARGO_PKG_VERSION"),
        " (plugin)"
    )));
    let agent = ureq::Agent::with_parts(config, DefaultConnector::new(), PublicOnly::default());
    let call = match method {
        "GET" => agent.get(url).call(),
        "HEAD" => agent.head(url).call(),
        _ => return Err(format!("plugins can't send {method} requests")),
    };
    let mut resp = call.map_err(|e| format!("couldn't reach {}: {e}", host(url)))?;
    let (status, content_type, location) = (resp.status().as_u16(), header(&resp, "content-type"), header(&resp, "location"));
    let mut body = Vec::new();
    // A HEAD answer has no body, though its headers may say it's compressed.
    if method != "HEAD" {
        resp.body_mut().with_config().reader().take(MAX_WEB_BYTES as u64 + 1).read_to_end(&mut body).map_err(|e| e.to_string())?;
    }
    if body.len() > MAX_WEB_BYTES {
        return Err(format!("the response from {} is larger than {} MB", host(url), MAX_WEB_BYTES >> 20));
    }
    Ok(HttpResponse { status, content_type, location, body })
}

/// `config` trusting the platform's certificates and waiting a few seconds at most. The body cap is
/// on the decoded body: a small compressed answer can't grow past it.
fn config(config: ureq::config::ConfigBuilder<ureq::typestate::AgentScope>) -> ureq::config::Config {
    let tls = ureq::tls::TlsConfig::builder().root_certs(ureq::tls::RootCerts::PlatformVerifier).build();
    config.tls_config(tls).timeout_connect(Some(Duration::from_secs(5))).timeout_global(Some(Duration::from_secs(10))).build()
}

/// Resolves as usual but keeps only public addresses (see the module docs).
#[derive(Debug, Default)]
struct PublicOnly(ureq::unversioned::resolver::DefaultResolver);

impl Resolver for PublicOnly {
    fn resolve(
        &self,
        uri: &ureq::http::Uri,
        config: &ureq::config::Config,
        timeout: ureq::unversioned::transport::NextTimeout,
    ) -> Result<ureq::unversioned::resolver::ResolvedSocketAddrs, ureq::Error> {
        let mut addrs = self.empty();
        for a in self.0.resolve(uri, config, timeout)?.iter().filter(|a| public(a.ip())) {
            let _ = addrs.try_push(*a);
        }
        if addrs.is_empty() {
            return Err(ureq::Error::BadUri("it resolves only to this computer or the local network".into()));
        }
        Ok(addrs)
    }
}

/// Whether `ip` is on the internet: not this computer, the local network, a link-local, shared,
/// documentation or unspecified address.
fn public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            !(v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_documentation()
                || a == 0
                || (a == 100 && (64..128).contains(&b)))
        }
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => public(IpAddr::V4(v4)),
            None => {
                let first = v6.segments()[0];
                !(v6.is_loopback() || v6.is_unspecified() || (first & 0xfe00) == 0xfc00 || (first & 0xffc0) == 0xfe80)
            }
        },
    }
}

/// Header `name` of `resp` as text (empty when missing or not text).
fn header(resp: &ureq::http::Response<ureq::Body>, name: &str) -> String {
    resp.headers().get(name).and_then(|v| v.to_str().ok()).unwrap_or_default().to_string()
}

/// The host of `url`, for a message (never its path or query, which can carry tokens).
fn host(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    authority.rsplit_once('@').map_or(authority, |(_, host)| host)
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::time::Duration;

    use ureq::unversioned::resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver};
    use ureq::unversioned::transport::NextTimeout;

    use super::{PublicOnly, preview_agent};

    #[test]
    fn only_web_addresses_are_read_and_messages_name_only_the_host() {
        assert!(super::web("file:///etc/passwd").is_err());
        assert!(super::web("ftp://example.com/").is_err());
        assert!(super::http("http://example.com/", "GET").is_err(), "plugins get https only");
        assert_eq!(super::host("https://user:secret@example.com:8080/a?token=x"), "example.com:8080");
    }

    #[test]
    fn previews_refuse_loopback_private_and_metadata_addresses() {
        for address in ["127.0.0.1", "10.0.0.5", "172.16.1.1", "192.168.1.1", "169.254.169.254"] {
            let result = super::web(&format!("http://{address}/"));
            assert!(matches!(&result, Err(why) if why.contains("resolves only to this computer or the local network")), "{address}");
        }
    }

    #[derive(Debug)]
    struct FixtureResolver {
        port: u16,
        public_only: PublicOnly,
    }

    impl Resolver for FixtureResolver {
        fn resolve(&self, uri: &ureq::http::Uri, config: &ureq::config::Config, timeout: NextTimeout) -> Result<ResolvedSocketAddrs, ureq::Error> {
            // Admit only the redirect fixture so the test can stay on loopback.
            if uri.host() == Some("127.0.0.1") && uri.port_u16() == Some(self.port) {
                return DefaultResolver::default().resolve(uri, config, timeout);
            }
            self.public_only.resolve(uri, config, timeout)
        }
    }

    #[test]
    fn previews_refuse_redirects_to_private_addresses() {
        let source = TcpListener::bind("127.0.0.1:0").unwrap();
        let target = TcpListener::bind("127.0.0.1:0").unwrap();
        let source_addr = source.local_addr().unwrap();
        let target_addr = target.local_addr().unwrap();
        target.set_nonblocking(true).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = source.accept().unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut reader = BufReader::new(&mut stream);
            let mut line = String::new();
            loop {
                line.clear();
                assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
            }
            write!(stream, "HTTP/1.1 302 Found\r\nLocation: http://{target_addr}/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
        });
        let agent = preview_agent(FixtureResolver { port: source_addr.port(), public_only: PublicOnly::default() });
        let url = format!("http://{source_addr}/");
        let result = agent.get(url.as_str()).call();
        assert!(matches!(result, Err(ureq::Error::BadUri(why)) if why.contains("resolves only to this computer or the local network")));
        server.join().unwrap();
        assert!(matches!(target.accept(), Err(err) if err.kind() == std::io::ErrorKind::WouldBlock));
    }

    #[test]
    fn plugins_reach_only_public_addresses() {
        for local in [
            "127.0.0.1",
            "10.0.0.5",
            "172.16.1.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "::1",
            "fd00::1",
            "fe80::1",
            "::ffff:192.168.1.1",
        ] {
            assert!(!super::public(local.parse().unwrap()), "{local}");
        }
        for public in ["93.184.215.14", "2606:2800:21f:cb07:6820:80da:af6b:8b2c"] {
            assert!(super::public(public.parse().unwrap()), "{public}");
        }
    }
}
