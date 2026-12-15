//! Kameratest auf Gerät oder Emulator ohne App, zehn Sekunden Live-Scan:
//! `cargo build -p wg-config --example kamera --target <ziel>-linux-android`, dann die Datei mit
//! `adb push` nach /data/local/tmp legen und in `adb shell` starten.

#[cfg(target_os = "android")]
fn main() {
    use std::{
        sync::{
            atomic::{AtomicU32, Ordering},
            Arc,
        },
        time::{Duration, Instant},
    };
    use wg_config::CameraScanner;

    println!("Kamera vorhanden: {}", CameraScanner::is_available());
    // Zwei Durchläufe, damit auch Abbau und Neustart geprüft sind.
    for run in 1..=2 {
        let frames = Arc::new(AtomicU32::new(0));
        let counter = frames.clone();
        let scanner = CameraScanner::start(
            move |frame| {
                if counter.fetch_add(1, Ordering::Relaxed) == 0 {
                    println!("erstes Bild: {frame:?}");
                }
                if let Some(text) = frame.decode_qr() {
                    println!("QR-Code mit {} Zeichen", text.len());
                }
            },
            |error| println!("Fehler im Betrieb: {error}"),
        );
        match scanner {
            Ok(scanner) => {
                std::thread::sleep(Duration::from_secs(5));
                let start = Instant::now();
                drop(scanner);
                println!("Lauf {run}: {} Bilder, Abbau {:?}", frames.load(Ordering::Relaxed), start.elapsed());
            }
            Err(error) => println!("Lauf {run}: Start fehlgeschlagen: {error}"),
        }
    }
}

#[cfg(not(target_os = "android"))]
fn main() {
    println!("Nur für Android");
}
