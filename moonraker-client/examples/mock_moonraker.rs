//! Simulierter Drucker zum Ausprobieren der App ohne Hardware:
//! `cargo run -p moonraker-client --example mock_moonraker -- --listen 0.0.0.0:7125 --webcam-port 8080`

#[path = "mock/mod.rs"]
mod mock;

use std::{net::SocketAddr, process::exit};

use mock::{Mock, Options};

const USAGE: &str = "Aufruf: mock_moonraker [--listen ADRESSE:PORT] [--webcam-port PORT] [--api-key SCHLÜSSEL]
  [--print-seconds S] [--home-seconds S] [--restart-seconds S] [--heat-rate GRAD_JE_S] [--max-upload BYTE]
  [--fan-object NAME]   z. B. \"output_pin fan0\" wie bei Creality
  [--start-state ready|startup|error|shutdown|disconnected]";

fn value<T: std::str::FromStr>(name: &str, text: Option<String>) -> T {
    text.and_then(|t| t.parse().ok()).unwrap_or_else(|| {
        eprintln!("Ungültiger oder fehlender Wert für {name}\n{USAGE}");
        exit(2)
    })
}

#[tokio::main]
async fn main() {
    let mut listen: SocketAddr = ([0, 0, 0, 0], 7125).into();
    let mut webcam_port = 8080u16;
    let mut options = Options { verbose: true, ..Options::default() };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--listen" => listen = value(&arg, args.next()),
            "--webcam-port" => webcam_port = value(&arg, args.next()),
            "--api-key" => options.api_key = Some(value(&arg, args.next())),
            "--print-seconds" => options.print_seconds = value::<f64>(&arg, args.next()).max(1.0),
            "--home-seconds" => options.home_seconds = value::<f64>(&arg, args.next()).max(0.0),
            "--restart-seconds" => options.restart_seconds = value::<f64>(&arg, args.next()).max(0.0),
            "--heat-rate" => options.heat_rate = value::<f64>(&arg, args.next()).max(0.1),
            "--max-upload" => options.max_upload = value(&arg, args.next()),
            "--fan-object" => options.fan_object = value(&arg, args.next()),
            "--start-state" => options.start_state = value(&arg, args.next()),
            _ => {
                eprintln!("{USAGE}");
                exit(if arg == "--help" { 0 } else { 2 });
            }
        }
    }
    let mock = match Mock::start(listen, SocketAddr::new(listen.ip(), webcam_port), options).await {
        Ok(mock) => mock,
        Err(e) => {
            eprintln!("Start fehlgeschlagen: {e}");
            exit(1);
        }
    };
    println!("Moonraker: http://{}  Kamera: http://{}/?action=stream", mock.addr, mock.webcam_addr);
    if let Err(e) = tokio::signal::ctrl_c().await {
        eprintln!("Signal: {e}");
    }
}
