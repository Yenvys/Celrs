//! The only way out for Chromium: a local SOCKS5 proxy that connects to public addresses only.
//!
//! It resolves names itself and connects to exactly the address it checked, so redirects, frames,
//! websockets and names that change their address cannot reach this machine or its network.

use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt, copy_bidirectional};
use tokio::net::{TcpListener, TcpStream, lookup_host};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::timeout;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

pub(crate) type Allow = fn(IpAddr) -> bool;

#[derive(Default)]
pub(super) struct Seen {
    /// Address each host was reached at.
    pub ips: HashMap<String, IpAddr>,
    /// Why the latest failed connection failed.
    pub refused: Option<&'static str>,
}

pub(super) struct Guard {
    pub port: u16,
    pub seen: Arc<Mutex<Seen>>,
    task: JoinHandle<()>,
}

impl Guard {
    pub(super) async fn start(allow: Allow) -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let port = listener.local_addr()?.port();
        let seen = Arc::<Mutex<Seen>>::default();
        let shared = Arc::clone(&seen);
        let task = tokio::spawn(async move {
            // Dropped together with this task, which closes every connection.
            let mut connections = JoinSet::new();
            while let Ok((client, _)) = listener.accept().await {
                connections.spawn(serve(client, allow, Arc::clone(&shared)));
                while connections.try_join_next().is_some() {}
            }
        });
        Ok(Self { port, seen, task })
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// One SOCKS5 connection (RFC 1928, no login, CONNECT only).
async fn serve(mut client: TcpStream, allow: Allow, seen: Arc<Mutex<Seen>>) -> io::Result<()> {
    let [_, methods] = read(&mut client).await?;
    client.read_exact(&mut vec![0; usize::from(methods)]).await?;
    client.write_all(&[5, 0]).await?;

    let [_, _, _, kind] = read(&mut client).await?;
    let host = match kind {
        1 => Ipv4Addr::from(read::<4>(&mut client).await?).to_string(),
        4 => Ipv6Addr::from(read::<16>(&mut client).await?).to_string(),
        _ => {
            let [len] = read(&mut client).await?;
            let mut name = vec![0; usize::from(len)];
            client.read_exact(&mut name).await?;
            String::from_utf8_lossy(&name).into_owned()
        }
    };
    let port = u16::from_be_bytes(read(&mut client).await?);

    match connect(&host, port, allow).await {
        Ok(mut server) => {
            let ip = server.peer_addr()?.ip();
            seen.lock().unwrap_or_else(|e| e.into_inner()).ips.insert(host, ip);
            client.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
            copy_bidirectional(&mut client, &mut server).await?;
        }
        Err(why) => {
            seen.lock().unwrap_or_else(|e| e.into_inner()).refused = Some(why);
            client.write_all(&[5, 2, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
        }
    }
    Ok(())
}

async fn read<const N: usize>(client: &mut TcpStream) -> io::Result<[u8; N]> {
    let mut buf = [0; N];
    client.read_exact(&mut buf).await?;
    Ok(buf)
}

async fn connect(host: &str, port: u16, allow: Allow) -> Result<TcpStream, &'static str> {
    let found = lookup_host((host, port)).await.map_err(|_| "domain tidak ditemukan")?;
    let addrs: Vec<SocketAddr> = found.filter(|a| allow(a.ip())).collect();
    if addrs.is_empty() {
        return Err("alamat lokal atau jaringan pribadi tidak boleh dibuka");
    }
    timeout(CONNECT_TIMEOUT, TcpStream::connect(&addrs[..]))
        .await
        .ok()
        .and_then(Result::ok)
        .ok_or("server situsnya tidak bisa dihubungi")
}

pub(crate) fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, c, _] = ip.octets();
            !(ip.is_private()
                || ip.is_loopback()
                || ip.is_link_local()
                || ip.is_documentation()
                || a == 0
                || a >= 224
                || (a == 100 && (64..128).contains(&b))
                || (a == 192 && b == 0 && c == 0)
                || (a == 198 && (18..20).contains(&b)))
        }
        // Only the assigned public block, without the ranges in it that wrap an IPv4 address.
        IpAddr::V6(ip) => {
            let [a, b, ..] = ip.segments();
            a & 0xe000 == 0x2000 && a != 0x2002 && !(a == 0x2001 && (b == 0 || b == 0xdb8))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_public_addresses_pass() {
        for ip in ["1.1.1.1", "172.66.147.243", "100.128.0.1", "2606:4700::1111"] {
            assert!(is_public(ip.parse().unwrap()), "{ip}");
        }
        for ip in [
            "127.0.0.1", "0.0.0.0", "0.1.2.3", "10.1.2.3", "172.16.0.1", "192.168.1.1", "169.254.169.254",
            "100.64.0.1", "192.0.0.1", "198.18.0.1", "224.0.0.1", "240.0.0.1", "255.255.255.255", "::", "::1",
            "::ffff:127.0.0.1", "fc00::1", "fe80::1", "ff02::1", "64:ff9b::7f00:1", "2002:7f00:1::", "2001::1",
        ] {
            assert!(!is_public(ip.parse().unwrap()), "{ip}");
        }
    }

    /// Asks the proxy for `target`; `Some(stream)` when it connected.
    async fn through(guard: &Guard, target: &[u8], port: u16) -> Option<TcpStream> {
        let mut s = TcpStream::connect(("127.0.0.1", guard.port)).await.unwrap();
        s.write_all(&[5, 1, 0]).await.unwrap();
        let mut hello = [0; 2];
        s.read_exact(&mut hello).await.unwrap();
        assert_eq!(hello, [5, 0]);
        s.write_all(&[5, 1, 0]).await.unwrap();
        s.write_all(target).await.unwrap();
        s.write_all(&port.to_be_bytes()).await.unwrap();
        let mut reply = [0; 10];
        s.read_exact(&mut reply).await.unwrap();
        (reply[1] == 0).then_some(s)
    }

    /// A server that answers every connection with `hai`.
    async fn local_server() -> u16 {
        let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = server.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = server.accept().await {
                let _ = s.write_all(b"hai").await;
            }
        });
        port
    }

    #[tokio::test]
    async fn refuses_local_addresses_however_they_are_written() {
        let port = local_server().await;
        let guard = Guard::start(is_public).await.unwrap();
        let name = |n: &str| [&[3, n.len() as u8], n.as_bytes()].concat();
        for target in [
            vec![1, 127, 0, 0, 1],
            name("localhost"),
            name("127.0.0.1"),
            [&[4][..], &Ipv6Addr::LOCALHOST.octets()].concat(),
        ] {
            assert!(through(&guard, &target, port).await.is_none(), "{target:?}");
            assert!(guard.seen.lock().unwrap().refused.take().unwrap().contains("lokal"));
        }
    }

    #[tokio::test]
    async fn passes_data_to_allowed_addresses() {
        let port = local_server().await;
        let guard = Guard::start(|_| true).await.unwrap();
        let mut s = through(&guard, &[&[3, 9][..], b"127.0.0.1"].concat(), port).await.unwrap();
        let mut got = String::new();
        s.read_to_string(&mut got).await.unwrap();
        assert_eq!(got, "hai");
        assert_eq!(guard.seen.lock().unwrap().ips["127.0.0.1"], IpAddr::from([127, 0, 0, 1]));
    }
}
