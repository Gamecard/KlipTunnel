mod common;

use std::{
    io::ErrorKind,
    net::SocketAddr,
    sync::{
        atomic::{AtomicU64, Ordering::SeqCst},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

use common::*;
use core_types::{ConnectionMode, Connector, TunnelState, TunnelStatus};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::watch,
    time::{sleep, timeout},
};
use wg_tunnel::{EndpointResolver, HybridConnector, WgTcpStream, WgTunnel};

const IP: &str = "10.77.0.1";

async fn setup() -> (Server, WgTunnel) {
    let server = Server::start(client_public(), 2, None);
    let tunnel = WgTunnel::start(&client_profile(vec![server.peer(None)])).await.unwrap();
    (server, tunnel)
}

async fn wait_state(rx: &mut watch::Receiver<TunnelStatus>, secs: u64, f: impl Fn(&TunnelState) -> bool) -> TunnelStatus {
    let done = timeout(Duration::from_secs(secs), rx.wait_for(|s| f(&s.state))).await.is_ok();
    let now = rx.borrow().clone();
    assert!(done, "Zustand nicht erreicht: {now:?}");
    now
}

async fn until(secs: u64, what: &str, mut f: impl FnMut() -> bool) {
    let start = Instant::now();
    while !f() {
        assert!(start.elapsed() < Duration::from_secs(secs), "Zeitüberschreitung: {what}");
        sleep(Duration::from_millis(10)).await;
    }
}

async fn download(t: &WgTunnel, len: u64) {
    let mut s = t.connect(IP, SOURCE).await.unwrap();
    s.write_all(&len.to_be_bytes()).await.unwrap();
    let mut buf = vec![0; 32768];
    let mut pos = 0u64;
    loop {
        let n = s.read(&mut buf).await.unwrap();
        if n == 0 {
            break;
        }
        for (i, b) in buf[..n].iter().enumerate() {
            assert_eq!(*b, pattern(pos + i as u64), "Byte {}", pos + i as u64);
        }
        pos += n as u64;
    }
    assert_eq!(pos, len);
}

async fn upload(t: &WgTunnel, len: u64) {
    let mut s = t.connect(IP, SINK).await.unwrap();
    let mut sum = Sum::default();
    let mut pos = 0;
    while pos < len {
        let chunk: Vec<u8> = (pos..(pos + 20000).min(len)).map(pattern).collect();
        sum.add(&chunk);
        s.write_all(&chunk).await.unwrap();
        pos += chunk.len() as u64;
    }
    s.shutdown().await.unwrap();
    assert_eq!(s.read_u64().await.unwrap(), sum.0);
    assert_eq!(s.read(&mut [0; 8]).await.unwrap(), 0);
}

async fn echo(mut s: impl AsyncReadExt + AsyncWriteExt + Unpin, text: &[u8]) {
    s.write_all(text).await.unwrap();
    let mut b = vec![0; text.len()];
    s.read_exact(&mut b).await.unwrap();
    assert_eq!(b, text);
}

#[tokio::test(flavor = "multi_thread")]
async fn echo_status_and_connector() {
    let (_server, tunnel) = setup().await;
    let mut status = tunnel.status();
    let started = Instant::now();
    let c: Arc<dyn Connector> = Arc::new(HybridConnector::wireguard(tunnel.clone()));
    let mut s = c.connect(IP, ECHO).await.unwrap();
    assert!(started.elapsed() < Duration::from_secs(1), "{:?}", started.elapsed());
    assert_eq!((s.mode(), c.mode()), (ConnectionMode::WireGuard, ConnectionMode::WireGuard));
    echo(&mut s, b"moin").await;
    let st = wait_state(&mut status, 2, |s| *s == TunnelState::Up).await;
    assert_eq!(st.profile, "Test");
    assert!(st.endpoint.starts_with("127.0.0.1:"));
    sleep(Duration::from_millis(1300)).await;
    let st = status.borrow_and_update().clone();
    assert!(st.handshake_age.unwrap() >= Duration::from_millis(250));
    assert!(st.rx_bytes > 40 && st.tx_bytes > 40, "{st:?}");
    timeout(Duration::from_millis(1400), status.changed()).await.expect("Status muss jede Sekunde kommen").unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn bulk_both_directions() {
    let (_server, tunnel) = setup().await;
    let t = Instant::now();
    download(&tunnel, 8_000_000).await;
    let d = t.elapsed();
    let t = Instant::now();
    upload(&tunnel, 8_000_000).await;
    println!("8 MB herunter {d:?}, hinauf {:?}", t.elapsed());
    tokio::join!(download(&tunnel, 3_000_000), upload(&tunnel, 3_000_000));
}

#[tokio::test(flavor = "multi_thread")]
async fn full_duplex_echo_on_split_stream() {
    let (_server, tunnel) = setup().await;
    let s = tunnel.connect(IP, ECHO).await.unwrap();
    let (mut r, mut w) = tokio::io::split(s);
    let writer = tokio::spawn(async move {
        for chunk in 0..200u64 {
            let data: Vec<u8> = (chunk * 10000..(chunk + 1) * 10000).map(pattern).collect();
            w.write_all(&data).await.unwrap();
        }
        w.shutdown().await.unwrap();
    });
    let mut all = Vec::new();
    r.read_to_end(&mut all).await.unwrap();
    writer.await.unwrap();
    assert_eq!(all.len(), 2_000_000);
    assert!(all.iter().enumerate().all(|(i, b)| *b == pattern(i as u64)));
}

#[tokio::test(flavor = "multi_thread")]
async fn parallel_connections_and_no_leak() {
    let (server, tunnel) = setup().await;
    let tasks: Vec<_> = (0..24u64)
        .map(|i| {
            let t = tunnel.clone();
            tokio::spawn(async move {
                match i % 3 {
                    0 => download(&t, 700_000 + i).await,
                    1 => upload(&t, 700_000 + i).await,
                    _ => echo(t.connect(IP, ECHO).await.unwrap(), &i.to_be_bytes()).await,
                }
            })
        })
        .collect();
    for t in tasks {
        t.await.unwrap();
    }
    until(8, "Verbindungen der Gegenstelle geschlossen", || server.ctl.open_connections.load(SeqCst) == 0).await;
}

/// Die Gegenstelle meldet ein volles Fenster, ihre spätere Freigabe geht verloren: der Upload muss rasch weiterlaufen.
#[tokio::test(flavor = "multi_thread")]
async fn lost_window_update() {
    let (server, tunnel) = setup().await;
    server.ctl.sink_paused.store(true, SeqCst);
    let written = Arc::new(AtomicU64::new(0));
    let w = written.clone();
    let mut s = tunnel.connect(IP, SINK).await.unwrap();
    let writer = tokio::spawn(async move {
        let chunk = vec![7u8; 16384];
        while w.load(SeqCst) < 4_000_000 {
            s.write_all(&chunk).await.unwrap();
            w.fetch_add(chunk.len() as u64, SeqCst);
        }
    });
    // Warten, bis nichts mehr geht: Fenster der Gegenstelle und eigener Sendepuffer sind voll.
    let mut last = 0;
    loop {
        sleep(Duration::from_millis(500)).await;
        let now = written.load(SeqCst);
        if now == last {
            break;
        }
        last = now;
    }
    server.ctl.offline.store(true, SeqCst);
    server.ctl.sink_paused.store(false, SeqCst);
    sleep(Duration::from_millis(300)).await;
    server.ctl.offline.store(false, SeqCst);
    let t = Instant::now();
    until(10, "Upload läuft nach verlorener Fensterfreigabe weiter", || written.load(SeqCst) > last + 500_000).await;
    println!("Upload nach verlorener Fensterfreigabe weiter nach {:?}", t.elapsed());
    assert!(t.elapsed() < Duration::from_secs(3), "{:?}", t.elapsed());
    writer.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn half_close_and_reset() {
    let (server, tunnel) = setup().await;
    // Gegenstelle schließt zuerst: EOF lesen, danach noch senden können.
    let mut s = tunnel.connect(IP, HALF).await.unwrap();
    let mut b = Vec::new();
    s.read_to_end(&mut b).await.unwrap();
    assert_eq!(b, b"hallo");
    assert_eq!(s.read(&mut [0; 4]).await.unwrap(), 0);
    s.write_all(&[1; 5000]).await.unwrap();
    s.shutdown().await.unwrap();
    s.shutdown().await.unwrap();
    assert_eq!(s.write(b"x").await.unwrap_err().kind(), ErrorKind::BrokenPipe);
    assert_eq!(s.read(&mut [0; 4]).await.unwrap(), 0);

    // Abbruch durch die Gegenstelle weckt einen wartenden Leser.
    let mut s = tunnel.connect(IP, RESET).await.unwrap();
    s.write_all(b"x").await.unwrap();
    let e = timeout(Duration::from_secs(3), s.read(&mut [0; 4])).await.unwrap().unwrap_err();
    assert_eq!(e.kind(), ErrorKind::ConnectionReset);
    assert_eq!(s.write(b"x").await.unwrap_err().kind(), ErrorKind::ConnectionReset);
    s.shutdown().await.unwrap();

    // Geschlossener Port
    let t = Instant::now();
    let e = tunnel.connect(IP, CLOSED).await.unwrap_err();
    assert_eq!(e.kind(), ErrorKind::ConnectionRefused, "{e}");
    assert!(t.elapsed() < Duration::from_secs(2));

    // Fallenlassen mitten im Download muss die Gegenstelle erfahren.
    let mut d = tunnel.connect(IP, SOURCE).await.unwrap();
    d.write_all(&u64::MAX.to_be_bytes()).await.unwrap();
    d.read_exact(&mut [0; 1000]).await.unwrap();
    drop((d, s));
    until(3, "RST nach Drop", || server.ctl.open_connections.load(SeqCst) == 0).await;
}

/// smoltcp leert beim Ende von TIME-WAIT (10 s) den Empfangspuffer; ein langsamer Leser darf nichts verlieren.
#[tokio::test(flavor = "multi_thread")]
async fn slow_reader_after_both_sides_closed() {
    let (_server, tunnel) = setup().await;
    let mut s = tunnel.connect(IP, SOURCE).await.unwrap();
    s.write_all(&100_000u64.to_be_bytes()).await.unwrap();
    s.shutdown().await.unwrap();
    sleep(Duration::from_millis(11_500)).await;
    let mut b = Vec::new();
    s.read_to_end(&mut b).await.unwrap();
    assert_eq!(b.len(), 100_000);
    assert!(b.iter().enumerate().all(|(i, b)| *b == pattern(i as u64)));
}

#[tokio::test(flavor = "multi_thread")]
async fn rebind_mid_transfer() {
    let (server, tunnel) = setup().await;
    let t = tunnel.clone();
    let job = tokio::spawn(async move { tokio::join!(download(&t, 30_000_000), upload(&t, 30_000_000)) });
    for _ in 0..5 {
        sleep(Duration::from_millis(60)).await;
        tunnel.rebind();
    }
    job.await.unwrap();
    let mut ports = server.ctl.seen.lock().unwrap().clone();
    ports.sort();
    ports.dedup();
    assert!(ports.len() >= 5, "Gegenstelle sah nur {ports:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn peer_moves_like_dyndns() {
    let server = Server::start(client_public(), 2, None);
    let current = Arc::new(Mutex::new(server.addr()));
    let c = current.clone();
    let resolver: EndpointResolver = Arc::new(move |host, port| {
        assert_eq!((host.as_str(), port), ("heim.dyndns.test", 51820));
        let a: SocketAddr = *c.lock().unwrap();
        Box::pin(async move { Ok(vec![a]) })
    });
    let mut peer = server.peer(None);
    peer.endpoint = Some("heim.dyndns.test:51820".into());
    let tunnel = WgTunnel::start_with_resolver(&client_profile(vec![peer]), resolver).await.unwrap();
    let mut s = tunnel.connect(IP, ECHO).await.unwrap();
    echo(&mut s, b"vorher").await;

    // Mit rebind(): sofort über die neue Adresse, dieselbe TCP-Verbindung lebt weiter.
    *current.lock().unwrap() = server.change_port().await;
    tunnel.rebind();
    let t = Instant::now();
    echo(&mut s, b"nach rebind").await;
    assert!(t.elapsed() < Duration::from_secs(3), "{:?}", t.elapsed());

    // Ohne rebind(): der Tunnel merkt es selbst an den ausbleibenden Antworten.
    *current.lock().unwrap() = server.change_port().await;
    let t = Instant::now();
    timeout(Duration::from_secs(28), echo(&mut s, b"selbst gemerkt")).await.unwrap();
    println!("Adresswechsel ohne rebind() nach {:?} überwunden", t.elapsed());
}

#[tokio::test(flavor = "multi_thread")]
async fn peer_away_and_back() {
    let (server, tunnel) = setup().await;
    let mut status = tunnel.status();
    let mut s = tunnel.connect(IP, ECHO).await.unwrap();
    echo(&mut s, b"1").await;
    server.ctl.offline.store(true, SeqCst);
    sleep(Duration::from_secs(8)).await;
    // Beim Wiederkommen hat die Gegenstelle ihre Sitzung vergessen.
    server.ctl.restart.store(true, SeqCst);
    server.ctl.offline.store(false, SeqCst);
    tunnel.rebind();
    timeout(Duration::from_secs(15), echo(&mut s, b"2")).await.unwrap();
    wait_state(&mut status, 3, |s| *s == TunnelState::Up).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn dead_peer_is_reported_and_connection_times_out() {
    let (server, tunnel) = setup().await;
    let mut status = tunnel.status();
    let mut s = tunnel.connect(IP, ECHO).await.unwrap();
    echo(&mut s, b"1").await;
    server.ctl.offline.store(true, SeqCst);
    let t = Instant::now();
    // Nur lesen: der Abbruch muss durch TCP-Keepalive erkannt werden.
    let e = timeout(Duration::from_secs(45), s.read(&mut [0; 1])).await.unwrap().unwrap_err();
    println!("tote Verbindung erkannt nach {:?}: {e}", t.elapsed());
    let st = wait_state(&mut status, 10, |s| matches!(s, TunnelState::Failed(_))).await;
    println!("{:?}", st.state);
    server.ctl.offline.store(false, SeqCst);
    wait_state(&mut status, 8, |s| *s == TunnelState::Up).await;
    echo(tunnel.connect(IP, ECHO).await.unwrap(), b"wieder da").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn unresolvable_then_resolvable() {
    let server = Server::start(client_public(), 2, None);
    let answer = Arc::new(Mutex::new(None::<SocketAddr>));
    let a = answer.clone();
    let resolver: EndpointResolver = Arc::new(move |_, _| {
        let r = a.lock().unwrap().map(|a| vec![a]).ok_or_else(|| ErrorKind::NotFound.into());
        Box::pin(async move { r })
    });
    let tunnel = WgTunnel::start_with_resolver(&client_profile(vec![server.peer(None)]), resolver).await.unwrap();
    let mut status = tunnel.status();
    let st = wait_state(&mut status, 2, |s| matches!(s, TunnelState::Failed(_))).await;
    assert!(format!("{:?}", st.state).contains("nicht auflösbar"), "{st:?}");
    *answer.lock().unwrap() = Some(server.addr());
    echo(tunnel.connect(IP, ECHO).await.unwrap(), b"geht").await;
    wait_state(&mut status, 2, |s| *s == TunnelState::Up).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn falls_back_to_second_address() {
    let server = Server::start(client_public(), 2, None);
    let silent = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let addrs = vec![silent.local_addr().unwrap(), server.addr()];
    let resolver: EndpointResolver = Arc::new(move |_, _| {
        let a = addrs.clone();
        Box::pin(async move { Ok(a) })
    });
    let tunnel = WgTunnel::start_with_resolver(&client_profile(vec![server.peer(None)]), resolver).await.unwrap();
    let t = Instant::now();
    echo(tunnel.connect(IP, ECHO).await.unwrap(), b"zweite Adresse").await;
    println!("zweite Adresse nach {:?}", t.elapsed());
}

#[tokio::test(flavor = "multi_thread")]
async fn lossy_link() {
    let (server, tunnel) = setup().await;
    echo(tunnel.connect(IP, ECHO).await.unwrap(), b"warm").await;
    server.ctl.loss.store(30, SeqCst);
    let t = Instant::now();
    tokio::join!(download(&tunnel, 2_000_000), upload(&tunnel, 2_000_000));
    println!("2+2 MB bei 3 % Verlust in {:?}", t.elapsed());
}

#[tokio::test(flavor = "multi_thread")]
async fn several_peers_and_allowed_ips() {
    // Beide Gegenstellen haben intern dieselbe Adresse 10.77.0.1; nur die mit dem längeren Präfix darf gefragt werden.
    let psk = [9; 32];
    let (wide, narrow) = (Server::start(client_public(), 2, None), Server::start(client_public(), 3, Some(psk)));
    let mut a = wide.peer(None);
    a.allowed_ips = vec!["10.0.0.0/8".parse().unwrap()];
    let mut b = narrow.peer(Some(psk));
    b.allowed_ips = vec!["10.77.0.1/32".parse().unwrap()];
    let tunnel = WgTunnel::start(&client_profile(vec![a, b])).await.unwrap();
    echo(tunnel.connect(IP, ECHO).await.unwrap(), b"eng").await;
    assert_eq!((wide.ctl.syns.load(SeqCst), narrow.ctl.syns.load(SeqCst)), (0, 1));

    // Antworten mit einer Quelladresse außerhalb der AllowedIPs werden verworfen.
    narrow.ctl.spoof.store(true, SeqCst);
    assert!(timeout(Duration::from_millis(1500), tunnel.connect(IP, ECHO)).await.is_err());

    let e = tunnel.connect("192.168.5.5", 80).await.unwrap_err();
    assert!(e.kind() == ErrorKind::HostUnreachable && e.to_string().contains("AllowedIPs"), "{e}");
    let e = tunnel.connect("fd00::1", 80).await.unwrap_err();
    assert!(e.to_string().contains("IPv4"), "{e}");
}

#[tokio::test(flavor = "multi_thread")]
async fn names_are_resolved_through_tunnel() {
    let server = Server::start(client_public(), 2, None);
    let mut p = client_profile(vec![server.peer(None)]);
    // Der erste Server liegt außerhalb der AllowedIPs und darf nicht benutzt werden.
    p.dns = vec!["9.9.9.9".parse().unwrap(), IP.parse().unwrap()];
    let tunnel = WgTunnel::start(&p).await.unwrap();
    echo(tunnel.connect("Drucker.test", ECHO).await.unwrap(), b"direkt").await;
    echo(tunnel.connect("alias.test", ECHO).await.unwrap(), b"cname").await;
    let before = server.ctl.syns.load(SeqCst);
    echo(tunnel.connect("drucker.test.", ECHO).await.unwrap(), b"gemerkt").await;
    assert_eq!(server.ctl.syns.load(SeqCst), before + 1);
    let e = tunnel.connect("gibtsnicht.invalid", ECHO).await.unwrap_err().to_string();
    assert!(e.contains("nicht auflösbar") && e.contains("unbekannt"), "{e}");
    // Rückfall auf das System, wenn der DNS-Server im Tunnel nicht antwortet; localhost liegt außerhalb der AllowedIPs.
    server.ctl.dns_dead.store(true, SeqCst);
    let e = tunnel.connect("localhost", ECHO).await.unwrap_err().to_string();
    assert!(e.contains("127.0.0.1") && e.contains("AllowedIPs"), "{e}");
}

#[tokio::test(flavor = "multi_thread")]
async fn task_ends_with_last_handle() {
    let (server, tunnel) = setup().await;
    let mut status = tunnel.status();
    let mut s = tunnel.connect(IP, ECHO).await.unwrap();
    let clone = tunnel.clone();
    drop(tunnel);
    drop(clone);
    // Ein offener Stream hält den Tunnel.
    echo(&mut s, b"lebt").await;
    sleep(Duration::from_millis(300)).await;
    assert_eq!(status.borrow().state, TunnelState::Up);
    drop(s);
    wait_state(&mut status, 3, |s| *s == TunnelState::Down).await;
    // Der Kanal schließt, wenn der Task alles freigegeben hat.
    let closed = async { while status.changed().await.is_ok() {} };
    timeout(Duration::from_secs(1), closed).await.unwrap();
    until(2, "FIN angekommen", || server.ctl.open_connections.load(SeqCst) == 0).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn shutdown_fails_streams() {
    let (server, tunnel) = setup().await;
    let mut s: WgTcpStream = tunnel.connect(IP, ECHO).await.unwrap();
    let t = tunnel.clone();
    let reader = tokio::spawn(async move { s.read(&mut [0; 1]).await.unwrap_err().kind() });
    let pending = tokio::spawn(async move { t.connect("10.77.0.99", 80).await.unwrap_err().kind() });
    sleep(Duration::from_millis(100)).await;
    tunnel.shutdown();
    assert_eq!(timeout(Duration::from_secs(1), reader).await.unwrap().unwrap(), ErrorKind::NotConnected);
    assert_eq!(timeout(Duration::from_secs(1), pending).await.unwrap().unwrap(), ErrorKind::NotConnected);
    assert_eq!(tunnel.connect(IP, ECHO).await.unwrap_err().kind(), ErrorKind::NotConnected);
    assert_eq!(tunnel.status().borrow().state, TunnelState::Down);
    until(2, "RST angekommen", || server.ctl.open_connections.load(SeqCst) == 0).await;
}

/// Wird die Runtime beendet, während ein Stream woanders noch lebt, darf nichts hängen.
#[test]
fn runtime_dropped() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (_server, tunnel, mut s) = rt.block_on(async {
        let (server, tunnel) = setup().await;
        let s = tunnel.connect(IP, ECHO).await.unwrap();
        (server, tunnel, s)
    });
    drop(rt);
    let rt = tokio::runtime::Runtime::new().unwrap();
    let e = rt.block_on(async { s.read(&mut [0; 1]).await.unwrap_err() });
    assert_eq!(e.kind(), ErrorKind::NotConnected);
    assert_eq!(tunnel.status().borrow().state, TunnelState::Down);
}

#[tokio::test(flavor = "multi_thread")]
async fn lan_connector() {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (mut s, _) = l.accept().await.unwrap();
        let (mut r, mut w) = s.split();
        tokio::io::copy(&mut r, &mut w).await.unwrap();
    });
    let c = HybridConnector::lan();
    let mut s = c.connect("127.0.0.1", port).await.unwrap();
    assert_eq!(s.mode(), ConnectionMode::Lan);
    echo(&mut s, b"lan").await;
    let e = c.connect("127.0.0.1", 1).await.unwrap_err();
    assert!(e.kind() == ErrorKind::ConnectionRefused && e.to_string().contains("abgelehnt"), "{e}");
}
