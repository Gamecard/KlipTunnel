//! Prüfwerkzeug für den Tunnel gegen eine beliebige WireGuard-Gegenstelle.
//!
//! ```text
//! wg_probe key=<privat> addr=10.0.0.2/32 peer=<öffentlich> endpoint=host:port allowed=10.0.0.0/24 \
//!          [psk=…] [dns=…] [keepalive=25] [mtu=1420] -- <Befehl> …
//!   get  <host> <port> <pfad>            HTTP-GET, meldet Status, Bytes, Adler-32, Durchsatz
//!   put  <host> <port> <pfad> <bytes>    HTTP-PUT mit Zufallsmuster, vergleicht die vom Server gemeldete Adler-32
//!   ping <host> <port> <anzahl>          Zeit für TCP-Verbindungsaufbau
//!   many <host> <port> <pfad> <anzahl>   parallele GETs
//!   watch <host> <port> <sekunden>       hält eine Verbindung, sendet jede Sekunde eine Zeile an einen Echo-Dienst
//! ```
use std::{
    error::Error,
    time::{Duration, Instant},
};

use core_types::{TunnelState, WgPeer, WgProfile};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    time::timeout,
};
use wg_tunnel::WgTunnel;

type Res<T> = Result<T, Box<dyn Error + Send + Sync>>;

struct Adler(u32, u32);
impl Adler {
    fn add(&mut self, data: &[u8]) {
        for chunk in data.chunks(5000) {
            for b in chunk {
                self.0 += u32::from(*b);
                self.1 += self.0;
            }
            self.0 %= 65521;
            self.1 %= 65521;
        }
    }
    fn value(&self) -> u32 {
        self.1 << 16 | self.0
    }
}

struct Response {
    status: String,
    adler: Option<u32>,
    bytes: u64,
    sum: u32,
}

async fn read_response(stream: impl tokio::io::AsyncRead + Unpin) -> Res<Response> {
    let mut r = BufReader::with_capacity(65536, stream);
    let mut status = String::new();
    r.read_line(&mut status).await?;
    let (mut adler, mut length) = (None, None);
    loop {
        let mut line = String::new();
        if r.read_line(&mut line).await? == 0 || line.trim().is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            match k.to_ascii_lowercase().as_str() {
                "x-adler" => adler = Some(v.trim().parse()?),
                "content-length" => length = Some(v.trim().parse::<u64>()?),
                _ => {}
            }
        }
    }
    let (mut sum, mut bytes) = (Adler(1, 0), 0);
    let mut buf = vec![0; 65536];
    while length != Some(bytes) {
        let n = r.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        sum.add(&buf[..n]);
        bytes += n as u64;
    }
    if length.is_some_and(|l| l != bytes) {
        return Err(format!("nur {bytes} von {length:?} Bytes empfangen").into());
    }
    Ok(Response { status: status.trim().to_owned(), adler, bytes, sum: sum.value() })
}

fn mbit(bytes: u64, t: Duration) -> f64 {
    bytes as f64 * 8e-6 / t.as_secs_f64()
}

async fn get(t: &WgTunnel, host: &str, port: u16, path: &str) -> Res<Response> {
    let mut s = t.connect(host, port).await?;
    s.write_all(format!("GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n").as_bytes()).await?;
    let r = read_response(s).await?;
    if r.adler.is_some_and(|a| a != r.sum) {
        return Err("Prüfsumme falsch".into());
    }
    Ok(r)
}

async fn put(t: &WgTunnel, host: &str, port: u16, path: &str, len: u64) -> Res<()> {
    let mut s = t.connect(host, port).await?;
    s.write_all(format!("PUT {path} HTTP/1.1\r\nHost: {host}\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n").as_bytes())
        .await?;
    let (mut sum, mut left, mut x) = (Adler(1, 0), len, 1u32);
    while left > 0 {
        let chunk: Vec<u8> = (0..left.min(32768))
            .map(|_| {
                x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                (x >> 24) as u8
            })
            .collect();
        sum.add(&chunk);
        s.write_all(&chunk).await?;
        left -= chunk.len() as u64;
    }
    let r = read_response(s).await?;
    if r.adler != Some(sum.value()) {
        return Err(format!("Prüfsumme falsch ({})", r.status).into());
    }
    Ok(())
}

async fn watch(t: &WgTunnel, host: &str, port: u16, secs: u32) -> Res<()> {
    let mut s = BufReader::new(t.connect(host, port).await?);
    let mut worst = Duration::ZERO;
    for i in 0..secs {
        let sent = Instant::now();
        s.write_all(format!("{i}\n").as_bytes()).await?;
        let mut line = String::new();
        timeout(Duration::from_secs(28), s.read_line(&mut line)).await??;
        if line.trim() != i.to_string() {
            return Err(format!("falsche Antwort {line:?} auf {i}").into());
        }
        worst = worst.max(sent.elapsed());
        println!("echo {i} {} ms {:?}", sent.elapsed().as_millis(), t.status().borrow().state);
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    println!("ok watch worst_ms={}", worst.as_millis());
    Ok(())
}

#[tokio::main]
async fn main() -> Res<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let split = args.iter().position(|a| a == "--").ok_or("Aufruf siehe Quelltext (… -- Befehl)")?;
    let (options, command) = (&args[..split], &args[split + 1..]);
    let opt = |k: &str| options.iter().find_map(|a| a.strip_prefix(k)?.strip_prefix('='));
    let need = |k: &str| opt(k).ok_or(format!("{k}= fehlt"));
    let list = |s: &str| s.split(',').map(str::parse).collect::<Result<Vec<core_types::IpCidr>, _>>();

    let profile = WgProfile {
        name: "probe".into(),
        private_key: need("key")?.parse()?,
        addresses: list(need("addr")?)?,
        dns: opt("dns").map(|d| d.split(',').map(str::parse).collect()).transpose()?.unwrap_or_default(),
        mtu: opt("mtu").map(str::parse).transpose()?,
        peers: vec![WgPeer {
            public_key: need("peer")?.parse()?,
            preshared_key: opt("psk").map(str::parse).transpose()?,
            endpoint: Some(need("endpoint")?.to_owned()),
            allowed_ips: list(need("allowed")?)?,
            persistent_keepalive: opt("keepalive").map(str::parse).transpose()?,
        }],
    };
    let start = Instant::now();
    let tunnel = WgTunnel::start(&profile).await?;
    let mut status = tunnel.status();
    match timeout(Duration::from_secs(15), status.wait_for(|s| s.state == TunnelState::Up)).await {
        Ok(_) => println!("handshake_ms={:.2}", start.elapsed().as_secs_f64() * 1e3),
        Err(_) => return Err(format!("kein Handshake: {:?}", tunnel.status().borrow().state).into()),
    }

    let arg = |i: usize| command.get(i).map(String::as_str).ok_or("Befehl unvollständig");
    let (host, port) = (arg(1)?, arg(2)?.parse::<u16>()?);
    let t = Instant::now();
    match arg(0)? {
        "get" => {
            let r = get(&tunnel, host, port, arg(3)?).await?;
            println!("ok get „{}“ bytes={} mbit={:.1}", r.status, r.bytes, mbit(r.bytes, t.elapsed()));
        }
        "put" => {
            let len = arg(4)?.parse()?;
            put(&tunnel, host, port, arg(3)?, len).await?;
            let mbit = mbit(len, t.elapsed());
            tokio::time::sleep(Duration::from_millis(1100)).await;
            let sent = tunnel.status().borrow().tx_bytes;
            println!("ok put bytes={len} mbit={mbit:.1} tunnel_tx={sent} mehraufwand={:.1}%", 100.0 * (sent as f64 / len as f64 - 1.0));
        }
        "ping" => {
            for _ in 0..arg(3)?.parse::<u32>()? {
                let t0 = Instant::now();
                drop(tunnel.connect(host, port).await?);
                println!("connect_ms={:.2}", t0.elapsed().as_secs_f64() * 1e3);
            }
        }
        "many" => {
            let n = arg(4)?.parse::<usize>()?;
            let tasks: Vec<_> = (0..n)
                .map(|_| {
                    let (t, host, path) = (tunnel.clone(), host.to_owned(), command[3].clone());
                    tokio::spawn(async move { get(&t, &host, port, &path).await })
                })
                .collect();
            let mut total = 0;
            for task in tasks {
                total += task.await??.bytes;
            }
            println!("ok many n={n} bytes={total} mbit={:.1}", mbit(total, t.elapsed()));
        }
        "watch" => watch(&tunnel, host, port, arg(3)?.parse()?).await?,
        other => return Err(format!("unbekannter Befehl {other}").into()),
    }
    drop(tunnel);
    // Endet der Hintergrund-Task sauber?
    timeout(Duration::from_secs(5), status.wait_for(|s| s.state == TunnelState::Down)).await??;
    Ok(())
}
