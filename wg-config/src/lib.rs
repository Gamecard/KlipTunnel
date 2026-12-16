//! WireGuard-Profile: `.conf`-Parser, QR-Codes aus Bildern und Kamera, Speicherung, Dateiauswahl.
//!
//! - [`parse_conf`] / [`to_conf`]: Standard-WireGuard-Konfiguration
//! - [`decode_qr_image`] / [`decode_qr_luma`]: QR-Codes aus Fotos, Screenshots und Kamerabildern
//! - [`ProfileStore`] / [`SettingsStore`]: JSON-Dateien im privaten App-Verzeichnis
//! - [`pick_qr_image`] / [`pick_gcode_file`]: Systemauswahl
//! - `CameraScanner` (nur Android): Live-Bilder der Rückkamera über das NDK

#[cfg(target_os = "android")]
mod camera;
mod conf;
mod frame;
mod picker;
mod qr;
mod store;

#[cfg(target_os = "android")]
pub use camera::{CameraError, CameraScanner};
pub use conf::{parse_conf, sanitize_profile_name, to_conf, ConfError, ConfErrorKind};
pub use frame::LumaFrame;
pub use picker::{
    pick_conf_file, pick_gcode_file, pick_lang_file, pick_qr_image, PickedConf, PickedGcode, PickedLang, CONF_EXTENSIONS,
    GCODE_EXTENSIONS, LANG_EXTENSIONS, MAX_CONF_BYTES, MAX_IMAGE_BYTES, MAX_LANG_BYTES,
};
pub use qr::{decode_qr_image, decode_qr_luma, QrError};
pub use store::{ProfileStore, SettingsStore, StoreError, StoredTranslation, TranslationStore};
