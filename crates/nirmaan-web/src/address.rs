//! Which addresses a fetch may reach. A page fetched on a model's say-so must not
//! become a way into the user's network or a cloud machine's credentials.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

pub use nirmaan_core::Reach;
use reqwest::Url;

#[derive(Debug, Clone)]
pub struct Target {
    pub url: Url,
    pub reach: Reach,
}

impl Target {
    /// The host, with the port when it is not the usual one.
    pub fn site(&self) -> String {
        let host = self.url.host_str().unwrap_or_default();
        match self.url.port() {
            Some(port) => format!("{host}:{port}"),
            None => host.to_string(),
        }
    }
}

/// Parse and classify. A missing scheme means `http` on this machine and
/// `https` anywhere else.
pub fn target(raw: &str) -> Result<Target, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("the URL is empty".into());
    }
    let with_scheme = if raw.contains("://") {
        raw.to_string()
    } else {
        let host = raw.split(['/', '?', '#']).next().unwrap_or_default();
        let local = ["localhost", "127.0.0.1", "[::1]", "0.0.0.0"]
            .iter()
            .any(|h| host == *h || host.starts_with(&format!("{h}:")));
        format!("{}://{raw}", if local { "http" } else { "https" })
    };
    let url = Url::parse(&with_scheme).map_err(|e| format!("not a valid URL: {e}"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("only http and https URLs can be fetched".into());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("the URL carries a user name or password; remove it".into());
    }
    let reach = reach(&url)?;
    Ok(Target { url, reach })
}

/// Classify by the host as written. Names are checked again once resolved.
pub fn reach(url: &Url) -> Result<Reach, String> {
    let host = url.host_str().ok_or("the URL has no host")?;
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = bare.parse::<IpAddr>() {
        return of_ip(ip);
    }
    let name = bare.trim_end_matches('.').to_ascii_lowercase();
    if name == "localhost" || name.ends_with(".localhost") {
        return Ok(Reach::Local);
    }
    if matches!(
        name.as_str(),
        "metadata.google.internal" | "metadata.goog" | "metadata"
    ) {
        return Err(forbidden());
    }
    const PRIVATE_SUFFIXES: [&str; 5] = [".local", ".internal", ".lan", ".home", ".home.arpa"];
    if !name.contains('.') || PRIVATE_SUFFIXES.iter().any(|s| name.ends_with(s)) {
        return Ok(Reach::Private);
    }
    Ok(Reach::Public)
}

fn forbidden() -> String {
    "that address serves a cloud machine's credentials or is not a normal host; it is never fetched"
        .into()
}

pub fn of_ip(ip: IpAddr) -> Result<Reach, String> {
    match ip {
        IpAddr::V4(v4) => of_v4(v4),
        IpAddr::V6(v6) => of_v6(v6),
    }
}

fn of_v4(ip: Ipv4Addr) -> Result<Reach, String> {
    let [a, b, c, _] = ip.octets();
    // Link-local covers the usual metadata service, 169.254.169.254.
    if ip.is_link_local()
        || ip.is_multicast()
        || ip.is_broadcast()
        || ip == Ipv4Addr::new(100, 100, 100, 200)
    {
        return Err(forbidden());
    }
    if ip.is_loopback() || a == 0 {
        return Ok(Reach::Local);
    }
    let shared = a == 100 && (64..128).contains(&b);
    let benchmark = a == 198 && (b == 18 || b == 19);
    let special = a == 192 && b == 0 && (c == 0 || c == 2);
    if ip.is_private() || shared || benchmark || special || a >= 240 {
        return Ok(Reach::Private);
    }
    Ok(Reach::Public)
}

fn of_v6(ip: Ipv6Addr) -> Result<Reach, String> {
    let s = ip.segments();
    if ip.is_loopback() || ip.is_unspecified() {
        return Ok(Reach::Local);
    }
    // IPv4 carried inside IPv6: mapped, NAT64 and 6to4 are judged as IPv4.
    let embedded = |high: u16, low: u16| {
        let [a, b] = high.to_be_bytes();
        let [c, d] = low.to_be_bytes();
        of_v4(Ipv4Addr::new(a, b, c, d))
    };
    if s[..5] == [0, 0, 0, 0, 0] && (s[5] == 0xffff || s[5] == 0) {
        return embedded(s[6], s[7]);
    }
    if s[..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
        return embedded(s[6], s[7]);
    }
    if s[0] == 0x2002 {
        return embedded(s[1], s[2]);
    }
    let link_local = s[0] & 0xffc0 == 0xfe80;
    let aws_metadata = ip == Ipv6Addr::new(0xfd00, 0xec2, 0, 0, 0, 0, 0, 0x254);
    if link_local || aws_metadata || ip.is_multicast() {
        return Err(forbidden());
    }
    // Unique local, and the old site-local range.
    if s[0] & 0xfe00 == 0xfc00 || s[0] & 0xffc0 == 0xfec0 {
        return Ok(Reach::Private);
    }
    Ok(Reach::Public)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(url: &str) -> Result<Reach, String> {
        target(url).map(|t| t.reach)
    }

    #[test]
    fn classifies_hosts() {
        for public in [
            "https://example.com/a",
            "docs.rs/tokio",
            "http://8.8.8.8",
            "https://[2606:4700::1111]/",
        ] {
            assert_eq!(of(public), Ok(Reach::Public), "{public}");
        }
        for local in [
            "localhost:3000",
            "http://127.0.0.1:8000/x",
            "http://127.9.9.9",
            "http://[::1]:5173",
            "http://0.0.0.0:80",
            "http://app.localhost",
            // Other spellings of 127.0.0.1.
            "http://2130706433/",
            "http://0x7f.1/",
            "http://[::ffff:127.0.0.1]/",
        ] {
            assert_eq!(of(local), Ok(Reach::Local), "{local}");
        }
        for private in [
            "http://192.168.1.1",
            "http://10.0.0.5",
            "http://172.20.1.1",
            "http://100.64.0.1",
            "http://[fd12::1]/",
            "http://router",
            "http://nas.local",
            "http://[::ffff:10.0.0.1]/",
        ] {
            assert_eq!(of(private), Ok(Reach::Private), "{private}");
        }
        for never in [
            "http://169.254.169.254/latest/meta-data/",
            "http://[::ffff:169.254.169.254]/",
            "http://[64:ff9b::a9fe:a9fe]/",
            "http://[fe80::1]/",
            "http://[fd00:ec2::254]/",
            "http://metadata.google.internal/",
            "http://100.100.100.200/",
            "http://224.0.0.1/",
            "file:///etc/passwd",
            "ftp://example.com",
            "https://user:pass@example.com",
            "",
        ] {
            assert!(of(never).is_err(), "{never}");
        }
    }

    #[test]
    fn adds_the_scheme() {
        assert_eq!(target("example.com").unwrap().url.scheme(), "https");
        assert_eq!(target("localhost:3000/x").unwrap().url.scheme(), "http");
        assert_eq!(target("localhost:3000").unwrap().site(), "localhost:3000");
        assert_eq!(
            target("https://a.example:443/x").unwrap().site(),
            "a.example"
        );
    }
}
