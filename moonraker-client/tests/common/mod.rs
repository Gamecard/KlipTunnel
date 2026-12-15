//! Verbinder und Sitzungs-Hülle für die Integrationstests.
#![allow(dead_code)] // nicht jeder Test nutzt alles

use std::{io, net::SocketAddr, sync::Arc, time::Duration};

use core_types::{
    BoxFuture, ConnectionMode, Connector, ConsoleLine, HybridStream, MoonrakerConfig, MoonrakerEvent, PrinterCommand, PrinterTelemetry,
};
use moonraker_client::{run_session, MoonrakerError};
use tokio::{net::TcpStream, sync::mpsc, task::JoinHandle, time::timeout};

pub struct Lan;

impl Connector for Lan {
    fn connect<'a>(&'a self, host: &'a str, port: u16) -> BoxFuture<'a, io::Result<HybridStream>> {
        Box::pin(async move {
            let stream = TcpStream::connect((host, port)).await?;
            stream.set_nodelay(true)?;
            Ok(HybridStream::new(ConnectionMode::Lan, stream))
        })
    }
    fn mode(&self) -> ConnectionMode {
        ConnectionMode::Lan
    }
}

pub fn lan() -> Arc<dyn Connector> {
    Arc::new(Lan)
}

pub fn config(addr: SocketAddr) -> MoonrakerConfig {
    MoonrakerConfig { host: addr.ip().to_string(), port: addr.port(), api_key: String::new() }
}

pub struct Client {
    pub commands: mpsc::UnboundedSender<PrinterCommand>,
    pub events: mpsc::UnboundedReceiver<MoonrakerEvent>,
    pub task: JoinHandle<Result<(), MoonrakerError>>,
    /// Alles, was bisher ankam
    pub seen: Vec<MoonrakerEvent>,
}

impl Client {
    pub fn start(connector: Arc<dyn Connector>, config: MoonrakerConfig) -> Self {
        let (commands, mut rx) = mpsc::unbounded_channel();
        let (tx, events) = mpsc::unbounded_channel();
        let task = tokio::spawn(async move { run_session(connector, config, &mut rx, tx).await });
        Self { commands, events, task, seen: Vec::new() }
    }

    pub fn send(&self, command: PrinterCommand) {
        self.commands.send(command).expect("Sitzung läuft");
    }

    pub fn gcode(&self, script: &str) {
        self.send(PrinterCommand::Gcode(script.to_owned()));
    }

    /// Wartet auf das nächste Ereignis, für das `pick` etwas liefert.
    pub async fn wait<T>(&mut self, what: &str, pick: impl Fn(&MoonrakerEvent) -> Option<T>) -> T {
        self.wait_for(what, Duration::from_secs(20), pick).await
    }

    pub async fn wait_for<T>(&mut self, what: &str, limit: Duration, pick: impl Fn(&MoonrakerEvent) -> Option<T>) -> T {
        let search = async {
            while let Some(event) = self.events.recv().await {
                let found = pick(&event);
                self.seen.push(event);
                if found.is_some() {
                    return found;
                }
            }
            None
        };
        match timeout(limit, search).await {
            Ok(Some(found)) => found,
            end => {
                let tail: Vec<_> = self.seen.iter().rev().take(6).collect();
                panic!("„{what}“ kam nicht ({}); zuletzt: {tail:?}", if end.is_err() { "Zeitlimit" } else { "Sitzung beendet" });
            }
        }
    }

    /// Wie [`Self::wait`], findet aber auch, was schon angekommen ist (verschiedene Anfragen überholen sich).
    pub async fn ensure<T>(&mut self, what: &str, pick: impl Fn(&MoonrakerEvent) -> Option<T>) -> T {
        match self.seen.iter().find_map(&pick) {
            Some(found) => found,
            None => self.wait(what, pick).await,
        }
    }

    pub async fn telemetry(&mut self, what: &str, check: impl Fn(&PrinterTelemetry) -> bool) -> PrinterTelemetry {
        self.wait(what, |e| match e {
            MoonrakerEvent::Telemetry(t) if check(t) => Some(t.clone()),
            _ => None,
        })
        .await
    }

    pub async fn connected(&mut self) {
        self.wait("Connected", |e| matches!(e, MoonrakerEvent::Connected).then_some(())).await;
    }

    /// Wartet, bis seit Sitzungsbeginn mindestens `n` Befehle fehlgeschlagen sind.
    pub async fn failures(&mut self, n: usize) -> Vec<String> {
        loop {
            let failed: Vec<String> = self.seen.iter().filter_map(|e| match e {
                MoonrakerEvent::CommandFailed { command, .. } => Some(command.clone()),
                _ => None,
            }).collect();
            if failed.len() >= n {
                return failed;
            }
            self.failure().await;
        }
    }

    pub async fn failure(&mut self) -> (String, String) {
        self.wait("CommandFailed", |e| match e {
            MoonrakerEvent::CommandFailed { command, error } => Some((command.clone(), error.clone())),
            _ => None,
        })
        .await
    }

    pub async fn console(&mut self, text: &str) -> ConsoleLine {
        self.wait(text, |e| match e {
            MoonrakerEvent::Console(l) if l.text.contains(text) => Some(l.clone()),
            _ => None,
        })
        .await
    }

    pub async fn end(&mut self) -> Result<(), MoonrakerError> {
        timeout(Duration::from_secs(20), &mut self.task).await.expect("Sitzung endet").expect("kein Panic")
    }

    /// Alles abholen, was bis zum Ende der Sitzung noch ankommt.
    pub async fn drain(&mut self) -> Vec<MoonrakerEvent> {
        let mut rest = Vec::new();
        while let Some(event) = self.events.recv().await {
            rest.push(event);
        }
        rest
    }
}
