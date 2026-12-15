//! Live-Bilder der Rückkamera über Camera2 im NDK (ab API 24).
//!
//! Ablauf: Die Kamera schreibt in einen `AImageReader`. Dessen Rückruf weckt nur einen eigenen
//! Arbeits-Thread, der das jeweils neueste Bild holt und an den Aufrufer gibt. Ist der Aufrufer langsam,
//! verwirft `AImageReader_acquireLatestImage` die übersprungenen Bilder; es staut sich nichts auf.
//!
//! Rückrufe des Systems bekommen keine Zeiger auf unseren Speicher, sondern eine Kennung, die in
//! [`REGISTRY`] nachgeschlagen wird. Ein verspäteter Rückruf nach dem Abbau findet dort nichts mehr
//! und tut nichts, unabhängig davon, wie die Android-Version die Threads beendet.

use std::{
    ffi::{c_int, c_void, CStr, CString},
    fmt,
    panic::{catch_unwind, AssertUnwindSafe},
    ptr,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Condvar, Mutex, MutexGuard, Weak,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use ndk_sys as ffi;

use crate::frame::{choose_size, pack_plane, LumaFrame};

// ndk-sys deklariert die Camera2-Funktionen, linkt die Bibliothek aber nicht.
#[link(name = "camera2ndk")]
extern "C" {}

/// Eins in Bearbeitung, eins fertig, eins in das die Kamera schreibt.
const MAX_IMAGES: i32 = 3;
const FRAME_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_CONSECUTIVE_FAILURES: u32 = 10;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CameraError {
    NoCamera,
    PermissionDenied,
    /// Von einer anderen App belegt
    InUse,
    /// Durch Geräterichtlinie oder Datenschutzschalter gesperrt
    Disabled,
    /// Kamera wurde entzogen, z. B. weil eine andere App sie übernommen hat
    Disconnected,
    /// Kamera läuft, liefert aber keine Bilder
    NoFrames,
    /// Sonstiger Fehler mit Arbeitsschritt und Android-Fehlercode
    Device { step: &'static str, code: i32 },
    /// Der Rückruf des Aufrufers ist abgestürzt
    Callback,
    Thread(String),
}

impl fmt::Display for CameraError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoCamera => f.write_str("Keine geeignete Kamera gefunden"),
            Self::PermissionDenied => f.write_str("Kein Zugriff auf die Kamera (Berechtigung fehlt)"),
            Self::InUse => f.write_str("Die Kamera wird von einer anderen App benutzt"),
            Self::Disabled => f.write_str("Die Kamera ist auf diesem Gerät gesperrt"),
            Self::Disconnected => f.write_str("Die Verbindung zur Kamera wurde getrennt"),
            Self::NoFrames => f.write_str("Die Kamera liefert keine Bilder"),
            Self::Device { step, code } => write!(f, "Kamerafehler ({step}, Code {code})"),
            Self::Callback => f.write_str("Interner Fehler bei der Bildauswertung"),
            Self::Thread(e) => write!(f, "Kamera-Thread konnte nicht gestartet werden: {e}"),
        }
    }
}

impl std::error::Error for CameraError {}

fn check_camera(step: &'static str, status: ffi::camera_status_t) -> Result<(), CameraError> {
    use ffi::camera_status_t as S;
    match status {
        S::ACAMERA_OK => Ok(()),
        S::ACAMERA_ERROR_PERMISSION_DENIED => Err(CameraError::PermissionDenied),
        S::ACAMERA_ERROR_CAMERA_IN_USE | S::ACAMERA_ERROR_MAX_CAMERA_IN_USE => Err(CameraError::InUse),
        S::ACAMERA_ERROR_CAMERA_DISABLED => Err(CameraError::Disabled),
        S::ACAMERA_ERROR_CAMERA_DISCONNECTED => Err(CameraError::Disconnected),
        other => Err(CameraError::Device { step, code: other.0 }),
    }
}

fn check_media(step: &'static str, status: ffi::media_status_t) -> Result<(), CameraError> {
    if status == ffi::media_status_t::AMEDIA_OK {
        Ok(())
    } else {
        Err(CameraError::Device { step, code: status.0 })
    }
}

// ───────────────────────────── Rückrufe des Systems ─────────────────────────────

#[derive(Default)]
struct State {
    image_pending: bool,
    stop: bool,
    error: Option<CameraError>,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn update(&self, f: impl FnOnce(&mut State)) {
        f(&mut self.lock());
        self.changed.notify_all();
    }
}

static REGISTRY: Mutex<Vec<(usize, Weak<Shared>)>> = Mutex::new(Vec::new());
static NEXT_ID: AtomicUsize = AtomicUsize::new(1);

/// Meldet die Kennung beim Verwerfen wieder ab.
struct Registration {
    id: usize,
}

impl Registration {
    fn new(shared: &Arc<Shared>) -> Self {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        REGISTRY.lock().unwrap_or_else(|e| e.into_inner()).push((id, Arc::downgrade(shared)));
        Self { id }
    }

    /// Wird nie dereferenziert, transportiert nur die Kennung.
    fn context(&self) -> *mut c_void {
        ptr::without_provenance_mut(self.id)
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        REGISTRY.lock().unwrap_or_else(|e| e.into_inner()).retain(|(id, _)| *id != self.id);
    }
}

/// Gemeinsamer Rumpf aller Rückrufe; fängt Paniken ab, weil sie nicht über die FFI-Grenze laufen dürfen.
fn on_callback(context: *mut c_void, f: impl FnOnce(&mut State)) {
    let result = catch_unwind(AssertUnwindSafe(|| {
        let id = context.addr();
        let shared = REGISTRY
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|(i, _)| *i == id)
            .and_then(|(_, shared)| shared.upgrade());
        if let Some(shared) = shared {
            shared.update(f);
        }
    }));
    if result.is_err() {
        log::error!("Panik in einem Kamera-Rückruf");
    }
}

unsafe extern "C" fn on_image(context: *mut c_void, _: *mut ffi::AImageReader) {
    on_callback(context, |s| s.image_pending = true);
}

unsafe extern "C" fn on_disconnected(context: *mut c_void, _: *mut ffi::ACameraDevice) {
    on_callback(context, |s| {
        s.error.get_or_insert(CameraError::Disconnected);
    });
}

unsafe extern "C" fn on_error(context: *mut c_void, _: *mut ffi::ACameraDevice, code: c_int) {
    on_callback(context, |s| {
        let error = match u32::try_from(code) {
            Ok(ffi::ERROR_CAMERA_IN_USE | ffi::ERROR_MAX_CAMERAS_IN_USE) => CameraError::InUse,
            Ok(ffi::ERROR_CAMERA_DISABLED) => CameraError::Disabled,
            _ => CameraError::Device { step: "Betrieb", code },
        };
        s.error.get_or_insert(error);
    });
}

unsafe extern "C" fn on_session_state(_: *mut c_void, _: *mut ffi::ACameraCaptureSession) {}

// ───────────────────────────── Kamera auswählen ─────────────────────────────

struct Manager(*mut ffi::ACameraManager);

impl Manager {
    fn new() -> Result<Self, CameraError> {
        // SAFETY: ohne Vorbedingungen; NULL wird geprüft.
        let manager = unsafe { ffi::ACameraManager_create() };
        if manager.is_null() {
            return Err(CameraError::Device { step: "Kameradienst", code: 0 });
        }
        Ok(Self(manager))
    }

    fn camera_ids(&self) -> Result<Vec<CString>, CameraError> {
        let mut list = ptr::null_mut();
        // SAFETY: Manager ist gültig, `list` ein gültiger Ausgabezeiger.
        check_camera("Kameraliste", unsafe { ffi::ACameraManager_getCameraIdList(self.0, &mut list) })?;
        if list.is_null() {
            return Ok(Vec::new());
        }
        // SAFETY: Bei Erfolg zeigt `list` auf `numCameras` nullterminierte Zeichenketten, gültig bis
        // deleteCameraIdList; sie werden vorher kopiert.
        unsafe {
            let count = usize::try_from((*list).numCameras).unwrap_or(0);
            let ids = (0..count)
                .map(|i| *(*list).cameraIds.add(i))
                .filter(|id| !id.is_null())
                .map(|id| CStr::from_ptr(id).to_owned())
                .collect();
            ffi::ACameraManager_deleteCameraIdList(list);
            Ok(ids)
        }
    }

    fn characteristics(&self, id: &CStr) -> Result<Metadata, CameraError> {
        let mut metadata = ptr::null_mut();
        // SAFETY: Manager und Kennung sind gültig, `metadata` ist ein gültiger Ausgabezeiger.
        check_camera("Kameraeigenschaften", unsafe {
            ffi::ACameraManager_getCameraCharacteristics(self.0, id.as_ptr(), &mut metadata)
        })?;
        if metadata.is_null() {
            return Err(CameraError::Device { step: "Kameraeigenschaften", code: 0 });
        }
        Ok(Metadata(metadata))
    }

    /// Rückkamera, sonst die erste brauchbare.
    fn choose_camera(&self) -> Result<Camera, CameraError> {
        let mut fallback = None;
        let mut last_error = None;
        for id in self.camera_ids()? {
            // Eine einzelne defekte Kamera soll die übrigen nicht verhindern.
            let metadata = match self.characteristics(&id) {
                Ok(metadata) => metadata,
                Err(e) => {
                    log::warn!("Kamera {id:?} übergangen: {e}");
                    last_error = Some(e);
                    continue;
                }
            };
            let Some(camera) = metadata.describe(id) else { continue };
            if camera.back {
                return Ok(camera);
            }
            fallback.get_or_insert(camera);
        }
        fallback.ok_or(last_error.unwrap_or(CameraError::NoCamera))
    }
}

impl Drop for Manager {
    fn drop(&mut self) {
        // SAFETY: stammt aus ACameraManager_create und wird genau einmal freigegeben.
        unsafe { ffi::ACameraManager_delete(self.0) }
    }
}

struct Camera {
    id: CString,
    back: bool,
    size: (i32, i32),
    rotation: u16,
    af_mode: Option<u8>,
}

struct Metadata(*mut ffi::ACameraMetadata);

impl Metadata {
    fn entry(&self, tag: ffi::acamera_metadata_tag, kind: u32) -> Option<ffi::ACameraMetadata_const_entry> {
        // SAFETY: Für diese reine C-Struktur aus Zahlen und Zeigern ist alles Null ein gültiger Wert.
        let mut entry: ffi::ACameraMetadata_const_entry = unsafe { std::mem::zeroed() };
        // SAFETY: Metadaten sind gültig, `entry` ist ein gültiger Ausgabezeiger.
        let status = unsafe { ffi::ACameraMetadata_getConstEntry(self.0, tag.0, &mut entry) };
        (status == ffi::camera_status_t::ACAMERA_OK && u32::from(entry.type_) == kind && entry.count > 0)
            .then_some(entry)
    }

    fn bytes(&self, tag: ffi::acamera_metadata_tag) -> &[u8] {
        match self.entry(tag, ffi::ACAMERA_TYPE_BYTE) {
            // SAFETY: Typ ist geprüft, also zeigt `u8_` auf `count` Werte, die mit den Metadaten leben.
            Some(e) if !unsafe { e.data.u8_ }.is_null() => unsafe {
                std::slice::from_raw_parts(e.data.u8_, e.count as usize)
            },
            _ => &[],
        }
    }

    fn ints(&self, tag: ffi::acamera_metadata_tag) -> &[i32] {
        match self.entry(tag, ffi::ACAMERA_TYPE_INT32) {
            // SAFETY: Typ ist geprüft, also zeigt `i32_` auf `count` Werte, die mit den Metadaten leben.
            Some(e) if !unsafe { e.data.i32_ }.is_null() => unsafe {
                std::slice::from_raw_parts(e.data.i32_, e.count as usize)
            },
            _ => &[],
        }
    }

    /// `None`, wenn die Kamera keine normalen YUV-Bilder liefert (z. B. reine Tiefenkamera).
    fn describe(&self, id: CString) -> Option<Camera> {
        use ffi::{
            acamera_metadata_enum_acamera_control_af_mode as Af, acamera_metadata_enum_acamera_lens_facing as Facing,
            acamera_metadata_enum_acamera_request_available_capabilities as Capability,
            acamera_metadata_enum_acamera_scaler_available_stream_configurations as Direction,
            acamera_metadata_tag as Tag,
        };
        let has = |tag, value: u32| self.bytes(tag).iter().any(|v| u32::from(*v) == value);

        if !has(
            Tag::ACAMERA_REQUEST_AVAILABLE_CAPABILITIES,
            Capability::ACAMERA_REQUEST_AVAILABLE_CAPABILITIES_BACKWARD_COMPATIBLE.0,
        ) {
            return None;
        }
        // Vierergruppen: Format, Breite, Höhe, Richtung
        let sizes: Vec<(i32, i32)> = self
            .ints(Tag::ACAMERA_SCALER_AVAILABLE_STREAM_CONFIGURATIONS)
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|c| {
                u32::try_from(c[0]) == Ok(ffi::AIMAGE_FORMATS::AIMAGE_FORMAT_YUV_420_888.0)
                    && u32::try_from(c[3]) == Ok(Direction::ACAMERA_SCALER_AVAILABLE_STREAM_CONFIGURATIONS_OUTPUT.0)
            })
            .map(|c| (c[1], c[2]))
            .collect();

        let af_mode = [Af::ACAMERA_CONTROL_AF_MODE_CONTINUOUS_PICTURE, Af::ACAMERA_CONTROL_AF_MODE_CONTINUOUS_VIDEO]
            .into_iter()
            .find(|mode| has(Tag::ACAMERA_CONTROL_AF_AVAILABLE_MODES, mode.0))
            .map(|mode| mode.0 as u8);
        let rotation = self.ints(Tag::ACAMERA_SENSOR_ORIENTATION).first().copied().unwrap_or(0);

        Some(Camera {
            id,
            back: has(Tag::ACAMERA_LENS_FACING, Facing::ACAMERA_LENS_FACING_BACK.0),
            size: choose_size(&sizes)?,
            rotation: rotation.rem_euclid(360) as u16,
            af_mode,
        })
    }
}

impl Drop for Metadata {
    fn drop(&mut self) {
        // SAFETY: stammt aus getCameraCharacteristics und wird genau einmal freigegeben.
        unsafe { ffi::ACameraMetadata_free(self.0) }
    }
}

// ───────────────────────────── Aufnahme ─────────────────────────────

/// Alle Objekte einer laufenden Aufnahme. NULL bedeutet „noch nicht angelegt“, dadurch räumt
/// [`Drop`] auch nach einem Fehler mitten im Aufbau richtig auf.
struct Capture {
    device: *mut ffi::ACameraDevice,
    session: *mut ffi::ACameraCaptureSession,
    request: *mut ffi::ACaptureRequest,
    target: *mut ffi::ACameraOutputTarget,
    output: *mut ffi::ACaptureSessionOutput,
    outputs: *mut ffi::ACaptureSessionOutputContainer,
    reader: *mut ffi::AImageReader,
    manager: Manager,
    // Das NDK kopiert diese Strukturen zwar, sichert das aber nicht zu.
    device_callbacks: Box<ffi::ACameraDevice_StateCallbacks>,
    session_callbacks: Box<ffi::ACameraCaptureSession_stateCallbacks>,
    image_listener: Box<ffi::AImageReader_ImageListener>,
}

// SAFETY: Camera2- und AImageReader-Objekte sind an keinen Thread gebunden und intern gesperrt;
// `Capture` besitzt sie allein und gibt keine Klone heraus.
unsafe impl Send for Capture {}

impl Capture {
    fn open(manager: Manager, camera: &Camera, context: *mut c_void) -> Result<Self, CameraError> {
        let mut c = Self {
            device: ptr::null_mut(),
            session: ptr::null_mut(),
            request: ptr::null_mut(),
            target: ptr::null_mut(),
            output: ptr::null_mut(),
            outputs: ptr::null_mut(),
            reader: ptr::null_mut(),
            manager,
            device_callbacks: Box::new(ffi::ACameraDevice_StateCallbacks {
                context,
                onDisconnected: Some(on_disconnected),
                onError: Some(on_error),
            }),
            session_callbacks: Box::new(ffi::ACameraCaptureSession_stateCallbacks {
                context,
                onClosed: Some(on_session_state),
                onReady: Some(on_session_state),
                onActive: Some(on_session_state),
            }),
            image_listener: Box::new(ffi::AImageReader_ImageListener { context, onImageAvailable: Some(on_image) }),
        };
        let format = ffi::AIMAGE_FORMATS::AIMAGE_FORMAT_YUV_420_888.0 as i32;

        // SAFETY: Jeder Aufruf benutzt nur Objekte, deren Anlegen unmittelbar davor erfolgreich geprüft
        // wurde (`?`), und schreibt in Felder von `c`. Alle Rückrufstrukturen leben in `c` und damit
        // länger als Kamera und Reader. Das Fenster gehört dem Reader und wird nicht selbst freigegeben.
        unsafe {
            check_media(
                "Bildpuffer",
                ffi::AImageReader_new(camera.size.0, camera.size.1, format, MAX_IMAGES, &mut c.reader),
            )?;
            check_media("Bildpuffer", ffi::AImageReader_setImageListener(c.reader, &mut *c.image_listener))?;
            let mut window = ptr::null_mut();
            check_media("Bildpuffer", ffi::AImageReader_getWindow(c.reader, &mut window))?;

            check_camera(
                "Öffnen",
                ffi::ACameraManager_openCamera(
                    c.manager.0,
                    camera.id.as_ptr(),
                    &mut *c.device_callbacks,
                    &mut c.device,
                ),
            )?;

            check_camera("Ausgabe", ffi::ACaptureSessionOutputContainer_create(&mut c.outputs))?;
            check_camera("Ausgabe", ffi::ACaptureSessionOutput_create(window, &mut c.output))?;
            check_camera("Ausgabe", ffi::ACaptureSessionOutputContainer_add(c.outputs, c.output))?;

            check_camera(
                "Aufnahmeauftrag",
                ffi::ACameraDevice_createCaptureRequest(
                    c.device,
                    ffi::ACameraDevice_request_template::TEMPLATE_PREVIEW,
                    &mut c.request,
                ),
            )?;
            check_camera("Aufnahmeauftrag", ffi::ACameraOutputTarget_create(window, &mut c.target))?;
            check_camera("Aufnahmeauftrag", ffi::ACaptureRequest_addTarget(c.request, c.target))?;
            if let Some(mode) = camera.af_mode {
                let status = ffi::ACaptureRequest_setEntry_u8(
                    c.request,
                    ffi::acamera_metadata_tag::ACAMERA_CONTROL_AF_MODE.0,
                    1,
                    &mode,
                );
                // Die Vorschau-Vorlage hat bereits einen brauchbaren Autofokus.
                if let Err(e) = check_camera("Autofokus", status) {
                    log::warn!("{e}");
                }
            }

            check_camera(
                "Sitzung",
                ffi::ACameraDevice_createCaptureSession(c.device, c.outputs, &*c.session_callbacks, &mut c.session),
            )?;
        }
        Ok(c)
    }

    fn start(&mut self) -> Result<(), CameraError> {
        // SAFETY: Sitzung und Auftrag sind nach `open` gültig; NULL für Rückrufe und Sequenznummer ist erlaubt.
        check_camera("Aufnahme", unsafe {
            ffi::ACameraCaptureSession_setRepeatingRequest(
                self.session,
                ptr::null_mut(),
                1,
                &mut self.request,
                ptr::null_mut(),
            )
        })
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        // SAFETY: Jeder Zeiger ist NULL oder gültig und wird genau einmal freigegeben. Reihenfolge: erst die
        // Aufnahme beenden, dann das Gerät schließen (wartet auf laufende Aufnahmen), danach die
        // Beschreibungen und zuletzt den Reader, in dessen Fenster die Kamera schreibt. Der Arbeits-Thread
        // benutzt den Reader zu diesem Zeitpunkt nicht mehr (siehe `CameraScanner::drop`).
        unsafe {
            if !self.session.is_null() {
                // Scheitert nach einem Gerätefehler erwartungsgemäß; geschlossen wird trotzdem.
                let status = ffi::ACameraCaptureSession_stopRepeating(self.session);
                if status != ffi::camera_status_t::ACAMERA_OK {
                    log::debug!("stopRepeating: {}", status.0);
                }
                ffi::ACameraCaptureSession_close(self.session);
            }
            if !self.device.is_null() {
                let status = ffi::ACameraDevice_close(self.device);
                if status != ffi::camera_status_t::ACAMERA_OK {
                    log::warn!("Kamera nicht sauber geschlossen: {}", status.0);
                }
            }
            if !self.request.is_null() {
                ffi::ACaptureRequest_free(self.request);
            }
            if !self.target.is_null() {
                ffi::ACameraOutputTarget_free(self.target);
            }
            if !self.outputs.is_null() {
                ffi::ACaptureSessionOutputContainer_free(self.outputs);
            }
            if !self.output.is_null() {
                ffi::ACaptureSessionOutput_free(self.output);
            }
            if !self.reader.is_null() {
                ffi::AImageReader_setImageListener(self.reader, ptr::null_mut());
                ffi::AImageReader_delete(self.reader);
            }
        }
        // `manager` gibt sich danach als Feld selbst frei.
    }
}

/// Laufender Live-Scan. Verwerfen beendet die Aufnahme und gibt die Kamera frei.
///
/// Verwerfen blockiert kurz (Kamera schließen, laufenden `on_frame`-Aufruf abwarten). `on_frame` darf daher
/// nicht auf den Thread warten, der den Scanner verwirft. Aus `on_frame`/`on_error` heraus darf er
/// verworfen werden.
pub struct CameraScanner {
    // Reihenfolge der Felder = Reihenfolge der Freigabe
    capture: Capture,
    registration: Registration,
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
}

impl CameraScanner {
    /// Startet die Rückkamera (sonst die erste brauchbare) mit etwa 1280×720.
    ///
    /// Voraussetzung: Die Laufzeitberechtigung CAMERA ist erteilt und die App im Vordergrund.
    /// Blockiert einige hundert Millisekunden; nicht auf dem UI- oder Tokio-Thread aufrufen.
    ///
    /// Beide Rückrufe laufen auf einem eigenen Thread. `on_error` kommt höchstens einmal; danach gibt es
    /// keine Bilder mehr, und der Scanner sollte verworfen werden, damit die Kamera frei wird.
    pub fn start(
        on_frame: impl FnMut(LumaFrame) + Send + 'static,
        on_error: impl FnOnce(CameraError) + Send + 'static,
    ) -> Result<Self, CameraError> {
        let manager = Manager::new()?;
        let camera = manager.choose_camera()?;
        log::info!(
            "Kamera {:?}: {}x{}, Drehung {}°, Autofokus {:?}",
            camera.id,
            camera.size.0,
            camera.size.1,
            camera.rotation,
            camera.af_mode
        );

        let shared = Arc::new(Shared::default());
        let registration = Registration::new(&shared);
        let capture = Capture::open(manager, &camera, registration.context())?;

        let reader = ReaderHandle(capture.reader);
        let worker_shared = shared.clone();
        let rotation = camera.rotation;
        // Ab hier räumt `Drop` auf, falls noch etwas scheitert.
        let mut scanner = Self { capture, registration, shared, worker: None };
        scanner.worker = Some(
            thread::Builder::new()
                .name("kamera-scan".into())
                .spawn(move || work(&worker_shared, &reader, rotation, on_frame, on_error))
                .map_err(|e| CameraError::Thread(e.to_string()))?,
        );
        scanner.capture.start()?;
        Ok(scanner)
    }

    /// Gibt es eine für den Scan brauchbare Kamera? Braucht keine Berechtigung, fragt aber den
    /// Kameradienst (einige Millisekunden) – Ergebnis merken statt je Bild abfragen.
    pub fn is_available() -> bool {
        Manager::new().and_then(|m| m.choose_camera()).is_ok()
    }
}

impl fmt::Debug for CameraScanner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "CameraScanner(#{})", self.registration.id)
    }
}

impl Drop for CameraScanner {
    fn drop(&mut self) {
        self.shared.update(|s| s.stop = true);
        if let Some(worker) = self.worker.take() {
            // Verwirft der Aufrufer den Scanner im Rückruf, läuft das hier auf dem Arbeits-Thread selbst.
            // Er prüft `stop` vor jedem Zugriff auf den Reader und fasst ihn danach nicht mehr an.
            if worker.thread().id() != thread::current().id() && worker.join().is_err() {
                log::error!("Kamera-Thread ist abgestürzt");
            }
        }
        // Danach werden die Felder freigegeben, `capture` zuerst.
    }
}

// ───────────────────────────── Arbeits-Thread ─────────────────────────────

struct ReaderHandle(*mut ffi::AImageReader);

// SAFETY: AImageReader ist intern gesperrt und an keinen Thread gebunden; `CameraScanner::drop`
// beendet den Arbeits-Thread, bevor der Reader gelöscht wird.
unsafe impl Send for ReaderHandle {}

fn work(
    shared: &Shared,
    reader: &ReaderHandle,
    rotation: u16,
    mut on_frame: impl FnMut(LumaFrame),
    on_error: impl FnOnce(CameraError),
) {
    let mut failures = 0;
    let error = loop {
        match wait_for_image(shared) {
            Wake::Stop => return,
            Wake::Error(e) => break e,
            Wake::Image => {}
        }
        match latest_frame(reader, rotation) {
            Ok(Some(frame)) => {
                failures = 0;
                if catch_unwind(AssertUnwindSafe(|| on_frame(frame))).is_err() {
                    break CameraError::Callback;
                }
            }
            Ok(None) => {}
            Err(e) => {
                log::warn!("Kamerabild übergangen: {e}");
                failures += 1;
                if failures >= MAX_CONSECUTIVE_FAILURES {
                    break e;
                }
            }
        }
    };
    log::warn!("Live-Scan beendet: {error}");
    if catch_unwind(AssertUnwindSafe(|| on_error(error))).is_err() {
        log::error!("Panik in der Fehlerbehandlung des Live-Scans");
    }
}

enum Wake {
    Image,
    Stop,
    Error(CameraError),
}

fn wait_for_image(shared: &Shared) -> Wake {
    let deadline = Instant::now() + FRAME_TIMEOUT;
    let mut state = shared.lock();
    loop {
        if state.stop {
            return Wake::Stop;
        }
        if let Some(e) = state.error.take() {
            return Wake::Error(e);
        }
        if std::mem::take(&mut state.image_pending) {
            return Wake::Image;
        }
        let now = Instant::now();
        if now >= deadline {
            return Wake::Error(CameraError::NoFrames);
        }
        state = shared.changed.wait_timeout(state, deadline - now).unwrap_or_else(|e| e.into_inner()).0;
    }
}

struct Image(*mut ffi::AImage);

impl Drop for Image {
    fn drop(&mut self) {
        // SAFETY: stammt aus acquireLatestImage und wird genau einmal freigegeben.
        unsafe { ffi::AImage_delete(self.0) }
    }
}

/// Neuestes Bild, ältere werden dabei verworfen. `None`, wenn gerade keines bereitliegt.
fn latest_frame(reader: &ReaderHandle, rotation: u16) -> Result<Option<LumaFrame>, CameraError> {
    const STEP: &str = "Bild lesen";
    let mut image = ptr::null_mut();
    // SAFETY: Der Reader lebt, solange der Arbeits-Thread läuft; `image` ist ein gültiger Ausgabezeiger.
    let status = unsafe { ffi::AImageReader_acquireLatestImage(reader.0, &mut image) };
    if status == ffi::media_status_t::AMEDIA_IMGREADER_NO_BUFFER_AVAILABLE {
        return Ok(None);
    }
    check_media(STEP, status)?;
    if image.is_null() {
        return Ok(None);
    }
    let image = Image(image);

    let (mut width, mut height, mut row_stride, mut pixel_stride) = (0, 0, 0, 0);
    let (mut data, mut len) = (ptr::null_mut(), 0);
    // SAFETY: Das Bild ist gültig, alle Ausgabezeiger auch. Ebene 0 (Y) gibt es bei YUV_420_888 immer.
    unsafe {
        check_media(STEP, ffi::AImage_getWidth(image.0, &mut width))?;
        check_media(STEP, ffi::AImage_getHeight(image.0, &mut height))?;
        check_media(STEP, ffi::AImage_getPlaneRowStride(image.0, 0, &mut row_stride))?;
        check_media(STEP, ffi::AImage_getPlanePixelStride(image.0, 0, &mut pixel_stride))?;
        check_media(STEP, ffi::AImage_getPlaneData(image.0, 0, &mut data, &mut len))?;
    }
    let unusable = CameraError::Device { step: STEP, code: 0 };
    let size = |v: i32| usize::try_from(v).map_err(|_| unusable.clone());
    let (w, h, row, pixel, len) = (size(width)?, size(height)?, size(row_stride)?, size(pixel_stride)?, size(len)?);
    if data.is_null() {
        return Err(unusable);
    }
    // SAFETY: getPlaneData liefert `len` lesbare Bytes, gültig bis AImage_delete; `image` lebt bis Funktionsende.
    let plane = unsafe { std::slice::from_raw_parts(data, len) };
    let data = pack_plane(w, h, row, pixel, plane).ok_or(unusable)?;
    Ok(Some(LumaFrame { width: width as u32, height: height as u32, data, rotation_degrees: rotation }))
}

// Der Aufrufer verwirft den Scanner auf einem anderen Thread.
const _: fn() = || {
    fn is_send<T: Send>() {}
    is_send::<CameraScanner>();
};
