//! Prüft Bilddateien mit dem QR-Leser der App: `cargo run -p wg-config --example pruef -- bild.png …`
//! Gibt nur aus, ob eine WireGuard-Konfiguration gefunden wurde, nie deren Inhalt.

fn main() {
    for path in std::env::args().skip(1) {
        let result = std::fs::read(&path)
            .map_err(|e| e.to_string())
            .and_then(|bytes| wg_config::decode_qr_image(&bytes).map_err(|e| e.to_string()))
            .and_then(|text| wg_config::parse_conf("Test", &text).map(|p| (text.len(), p.peers.len())).map_err(|e| e.to_string()));
        match result {
            Ok((chars, peers)) => println!("OK     {path}: WireGuard-Konfiguration, {chars} Zeichen, {peers} Peer(s)"),
            Err(e) => println!("FEHLER {path}: {e}"),
        }
    }
}
