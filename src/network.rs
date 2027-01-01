//! Network policy shared by the metadata, session and media clients.
use reqwest::{
    blocking::ClientBuilder,
    dns::{Addrs, Name, Resolve, Resolving},
};
use std::{
    io,
    net::{IpAddr, Ipv6Addr, SocketAddr},
    sync::Arc,
};

struct Ipv6Only;

fn native_v6(addr: &SocketAddr) -> bool {
    match addr.ip() {
        IpAddr::V6(ip) => {
            ip.to_ipv4_mapped().is_none()
                && !ip.is_unspecified()
                && ip.segments()[..6] != [0x64, 0xff9b, 0, 0, 0, 0]
        }
        IpAddr::V4(_) => false,
    }
}

impl Resolve for Ipv6Only {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let addresses: Vec<_> = tokio::net::lookup_host((name.as_str(), 0))
                .await?
                .filter(native_v6)
                .collect();
            if addresses.is_empty() {
                return Err(io::Error::new(
                    io::ErrorKind::AddrNotAvailable,
                    "域名没有可用的 IPv6 地址",
                )
                .into());
            }
            Ok(Box::new(addresses.into_iter()) as Addrs)
        })
    }
}

pub fn client_builder(ipv6_only: bool) -> ClientBuilder {
    let builder = reqwest::blocking::Client::builder();
    if ipv6_only {
        // All caller URLs must use allowlisted DNS names. A proxy would resolve
        // its own upstream addresses and could silently choose IPv4.
        builder
            .no_proxy()
            .dns_resolver(Arc::new(Ipv6Only))
            .local_address(IpAddr::V6(Ipv6Addr::UNSPECIFIED))
    } else {
        builder
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_address_families() {
        for ip in [
            "127.0.0.1:443",
            "[::ffff:192.0.2.1]:443",
            "[64:ff9b::c000:201]:443",
            "[::]:443",
        ] {
            assert!(!native_v6(&ip.parse().unwrap()));
        }
        assert!(native_v6(&"[2001:db8::1]:443".parse().unwrap()));
    }

    #[test]
    fn localhost_uses_only_ipv6() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::time::Duration;
        let v6 = TcpListener::bind("[::1]:0").unwrap();
        let port = v6.local_addr().unwrap().port();
        let v4 = TcpListener::bind(("127.0.0.1", port)).unwrap();
        v4.set_nonblocking(true).unwrap();
        std::thread::spawn(move || {
            if let Ok((mut s, _)) = v6.accept() {
                let _ = s.read(&mut [0; 2048]);
                let _ = s.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nv6",
                );
            }
        });
        let client = client_builder(true)
            .timeout(Duration::from_secs(2))
            .build()
            .unwrap();
        let target = format!("http://localhost:{port}/");
        assert_eq!(client.get(&target).send().unwrap().text().unwrap(), "v6");
        assert!(client.get(&target).send().is_err());
        assert_eq!(v4.accept().unwrap_err().kind(), io::ErrorKind::WouldBlock);
    }
}
