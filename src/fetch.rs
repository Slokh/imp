//! Downloads a public file (an image, a JSON document) into the workspace. Every hop is
//! resolved here and refused unless all its addresses are public, then connected to
//! exactly those addresses, so a link can't reach the host, the cluster or cloud metadata.

use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    time::Duration,
};

use nanocode_http::{Client, Url, redirect::Policy};

pub const MAX_BYTES: usize = 20 << 20;
const REDIRECTS: usize = 3;
const TIMEOUT: Duration = Duration::from_secs(45);
const AGENT: &str = "Mozilla/5.0 (compatible; imp/0.1; +https://discord.com)";

pub struct Fetched {
    pub bytes: Vec<u8>,
    pub kind: Option<String>,
    pub url: String,
}

pub async fn fetch(url: &str) -> Result<Fetched, String> {
    nanocode_executor::timeout(TIMEOUT, follow(url)).await.map_err(|_| "The download took too long".to_owned())?
}

async fn follow(start: &str) -> Result<Fetched, String> {
    let mut url = start.trim().to_owned();
    for _ in 0..=REDIRECTS {
        let (checked, host) = crate::web::page_url(&url).ok_or(format!("Only public http or https links can be fetched: {url}"))?;
        let parsed = Url::parse(&checked).map_err(|error| error.to_string())?;
        let port = parsed.port_or_known_default().unwrap_or(443);
        let addresses: Vec<SocketAddr> =
            nanocode_executor::lookup_host((host.as_str(), port)).await.map_err(|error| format!("{host} did not resolve: {error}"))?.collect();
        if addresses.is_empty() || !addresses.iter().all(|address| public(address.ip())) {
            return Err(format!("{host} is not a public address"));
        }
        let client = Client::builder().redirect(Policy::none()).no_proxy().resolve_to_addrs(&host, &addresses).build().map_err(|error| error.to_string())?;
        let mut response = client.get(checked.as_str()).header("user-agent", AGENT).send().await.map_err(|error| error.to_string())?;
        let status = response.status();
        if status.is_redirection() {
            let location = response.headers().get("location").and_then(|value| value.to_str().ok()).ok_or(format!("HTTP {status} without a location"))?;
            url = parsed.join(location).map_err(|error| error.to_string())?.to_string();
            continue;
        }
        if !status.is_success() {
            return Err(format!("HTTP {status} from {host}"));
        }
        if response.content_length().is_some_and(|length| length > MAX_BYTES as u64) {
            return Err("The file is larger than 20 MB".into());
        }
        let kind =
            response.headers().get("content-type").and_then(|value| value.to_str().ok()).map(|kind| kind.split(';').next().unwrap_or(kind).trim().to_owned());
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|error| error.to_string())? {
            bytes.extend_from_slice(&chunk);
            if bytes.len() > MAX_BYTES {
                return Err("The file is larger than 20 MB".into());
            }
        }
        return Ok(Fetched { bytes, kind, url: checked });
    }
    Err(format!("More than {REDIRECTS} redirects"))
}

/// Whether an address is on the public internet: not loopback, private, link-local,
/// shared (CGNAT), documentation, multicast or reserved.
fn public(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(v4) => public_v4(v4),
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => public_v4(v4),
            None => {
                let first = v6.segments()[0];
                // ::/16 holds loopback, unspecified and IPv4-compatible forms; 64:ff9b::/96 is NAT64.
                first != 0
                    && first != 0x64
                    && (first & 0xfe00) != 0xfc00
                    && (first & 0xffc0) != 0xfe80
                    && (first & 0xff00) != 0xff00
                    && !(first == 0x2001 && v6.segments()[1] == 0x0db8)
            }
        },
    }
}

fn public_v4(address: Ipv4Addr) -> bool {
    let [a, b, c, _] = address.octets();
    !(a == 0
        || a == 10
        || a == 127
        || a >= 224
        || (a == 100 && (64..128).contains(&b))
        || (a == 169 && b == 254)
        || (a == 172 && (16..32).contains(&b))
        || (a == 192 && b == 168)
        || (a == 192 && b == 0 && (c == 0 || c == 2))
        || (a == 198 && (18..20).contains(&b))
        || (a == 198 && b == 51 && c == 100)
        || (a == 203 && b == 0 && c == 113))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "network"]
    fn live_fetch() {
        let runtime = nanocode_executor::Builder::new_current_thread().enable_all().build().unwrap();
        runtime.block_on(async {
            let got = fetch("https://en.wikipedia.org/api/rest_v1/page/summary/Pizza").await.unwrap();
            let summary: serde_json::Value = serde_json::from_slice(&got.bytes).unwrap();
            let image = summary["originalimage"]["source"].as_str().unwrap().to_owned();
            let picture = fetch(&image).await.unwrap();
            println!("{} {:?} {} bytes", picture.url, picture.kind, picture.bytes.len());
            let moved = fetch("http://github.com/").await.unwrap();
            println!("redirected to {} ({} bytes)", moved.url, moved.bytes.len());
        });
    }

    #[test]
    fn only_public_addresses_pass() {
        let ok = |text: &str| public(text.parse().unwrap());
        assert!(ok("93.184.215.14") && ok("1.1.1.1") && ok("2606:4700::1111"));
        for blocked in [
            "127.0.0.1",
            "10.43.0.1",
            "172.20.1.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.100.1.1",
            "0.0.0.0",
            "224.0.0.1",
            "::1",
            "::",
            "::ffff:127.0.0.1",
            "::ffff:169.254.169.254",
            "fd00::1",
            "fe80::1",
            "ff02::1",
            "64:ff9b::a9fe:a9fe",
        ] {
            assert!(!ok(blocked), "{blocked}");
        }
    }

    #[test]
    fn refuses_links_to_the_host_before_connecting() {
        let runtime = nanocode_executor::Builder::new_current_thread().enable_all().build().unwrap();
        runtime.block_on(async {
            assert!(fetch("http://localhost:8080/").await.is_err());
            assert!(fetch("http://169.254.169.254/latest/meta-data").await.is_err());
            assert!(fetch("file:///etc/passwd").await.is_err());
        });
    }
}
