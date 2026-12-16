//! Betriebssystemfunktionen, die die Engine braucht; auf dem Rechner durch Attrappen ersetzbar.

use std::any::Any;

use wg_config::{PickedConf, PickedGcode, PickedLang};

pub type Camera = Box<dyn Any + Send>;
pub type PickResult<T> = Result<Option<T>, String>;

/// Graustufenbild der Kamera, dicht gepackt.
pub struct CameraFrame {
    pub width: usize,
    pub height: usize,
    pub data: Vec<u8>,
    pub rotation_degrees: u32,
}

pub trait Platform: Send + Sync + 'static {
    /// App ist sichtbar (Fenster vorhanden)
    fn is_foreground(&self) -> bool;
    /// Kein Systemdialog und keine andere App liegt davor
    fn has_focus(&self) -> bool;
    /// Kennung des aktiven Netzwerks; ändert sich beim Wechsel WLAN ↔ Mobilfunk.
    fn network_id(&self) -> Option<i64>;
    fn has_camera_permission(&self) -> bool;
    fn request_camera_permission(&self);
    /// Startet die Kamera; sie läuft, bis der Rückgabewert verworfen wird. Beides blockiert.
    /// `on_error` meldet einen späteren Ausfall, z. B. wenn eine andere App die Kamera übernimmt.
    fn start_camera(
        &self,
        on_frame: Box<dyn FnMut(CameraFrame) + Send>,
        on_error: Box<dyn FnOnce(String) + Send>,
    ) -> Result<Camera, String>;
    /// Adressen im lokalen Netz, an denen ein Drucker stehen kann; leer ohne WLAN oder Kabelnetz.
    fn lan_hosts(&self) -> Vec<std::net::Ipv4Addr> {
        crate::netinfo::lan_hosts(&crate::netinfo::interfaces())
    }
    /// Systemsprache des Geräts (ISO-639-Code wie `"de"` oder `"en"`), falls ermittelbar.
    fn system_language(&self) -> Option<String> {
        None
    }
    fn pick_image(&self, done: Box<dyn FnOnce(PickResult<Vec<u8>>) + Send>);
    fn pick_conf(&self, done: Box<dyn FnOnce(PickResult<PickedConf>) + Send>);
    fn pick_gcode(&self, done: Box<dyn FnOnce(PickResult<PickedGcode>) + Send>);
    fn pick_lang(&self, done: Box<dyn FnOnce(PickResult<PickedLang>) + Send>) {
        done(Ok(None));
    }
}
