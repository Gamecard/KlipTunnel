//! Android-Shell: `android_main`, JNI-Zugriffe und Plattformfunktionen.

use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use android_activity::AndroidApp;
use core_types::{Insets, UiBridge, UiHost};
use jni::{
    errors::Error as JniError,
    jni_sig, jni_str,
    objects::{JObject, JObjectArray, JString},
    strings::JNIStr,
    Env, JValue, JavaVM,
};
use printer_ui::PrinterApp;
use wg_config::{CameraScanner, PickedConf, PickedGcode, PickedLang};

use crate::{
    engine,
    platform::{Camera, CameraFrame, PickResult, Platform},
};

const CAMERA_PERMISSION: &str = "android.permission.CAMERA";
const PERMISSION_REQUEST_CODE: i32 = 1;
const INSETS_MAX_AGE: Duration = Duration::from_millis(500);

#[no_mangle]
fn android_main(app: AndroidApp) {
    android_logger::init_once(
        android_logger::Config::default()
            .with_max_level(log::LevelFilter::Info)
            .with_tag("KlipTunnel"),
    );
    if let Err(e) = run(app) {
        log::error!("App beendet: {e}");
    }
    // winit erlaubt nur eine Ereignisschleife je Prozess, Android verwendet den Prozess aber für den
    // nächsten Start wieder. Ein sauberer Neubeginn verhindert einen schwarzen Bildschirm.
    std::process::exit(0);
}

/// android-activity 0.6.1 hinterlegt in `ndk-context` die Application, `robius-file-picker` ruft darauf aber
/// Methoden der Activity auf und stürzt ab. Deshalb hier die Activity eintragen.
fn publish_activity(app: &AndroidApp) {
    // SAFETY: android-activity hat den Kontext vor `android_main` gesetzt, und noch läuft kein weiterer
    // Thread, der ihn liest. Die globale Referenz auf die Activity gehört `app`; der absichtlich nie
    // freigegebene Klon hält sie bis zum Prozessende gültig.
    unsafe {
        ndk_context::release_android_context();
        ndk_context::initialize_android_context(app.vm_as_ptr(), app.activity_as_ptr());
    }
    std::mem::forget(app.clone());
}

fn run(app: AndroidApp) -> Result<(), Box<dyn std::error::Error>> {
    // Nachbarordner von `files` im selben privaten App-Verzeichnis. Android nimmt ihn vom Cloud-Backup
    // aus; das Manifest-Modell von cargo-apk kennt `allowBackup` nicht.
    let data_dir = app.internal_data_path().ok_or("kein privates App-Verzeichnis")?.join("../no_backup");
    publish_activity(&app);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("net")
        .enable_all()
        .build()?;
    let handle = runtime.handle().clone();

    let options = eframe::NativeOptions { android_app: Some(app.clone()), ..Default::default() };
    eframe::run_native(
        "KlipTunnel",
        options,
        Box::new(move |cc| {
            let android = Arc::new(Android { app, has_camera: CameraScanner::is_available(), insets: Mutex::default() });
            let ctx = cc.egui_ctx.clone();
            let parts = {
                let _guard = handle.enter();
                engine::spawn(data_dir, android.clone(), Arc::new(move || ctx.request_repaint()))
            };
            let bridge = UiBridge {
                snapshot: parts.snapshot,
                webcam: parts.webcam,
                scan_preview: parts.scan_preview,
                commands: parts.commands,
                host: android,
            };
            Ok(Box::new(PrinterApp::new(cc, bridge)))
        }),
    )?;
    Ok(())
}

struct Android {
    app: AndroidApp,
    has_camera: bool,
    insets: Mutex<Option<CachedInsets>>,
}

/// Ergebnis der letzten Abfrage der Systemränder
#[derive(Clone, Copy)]
struct CachedInsets {
    window: (i32, i32),
    at: Instant,
    insets: Insets,
}

impl Android {
    /// Führt `f` mit der laufenden Activity aus. Java-Ausnahmen werden protokolliert und gelöscht,
    /// sonst bräche der nächste JNI-Aufruf den Prozess ab.
    fn with_activity<R>(&self, what: &str, f: impl FnOnce(&mut Env, &JObject) -> Result<R, JniError>) -> Option<R> {
        let activity = self.app.activity_as_ptr();
        if activity.is_null() {
            return None;
        }
        // SAFETY: android-activity liefert einen gültigen JavaVM-Zeiger, der so lange lebt wie der Prozess.
        let vm = unsafe { JavaVM::from_raw(self.app.vm_as_ptr().cast()) };
        vm.attach_current_thread(|env| {
            // SAFETY: globale Referenz im Besitz von `app`; JObject gibt sie beim Verwerfen nicht frei.
            let activity = unsafe { JObject::from_raw(env, activity.cast()) };
            // Eigener Rahmen: gibt lokale Referenzen auch auf dauerhaft angehängten Threads frei.
            let result = env.with_local_frame(64, |env| f(env, &activity));
            if env.exception_check() {
                env.exception_describe();
                env.exception_clear();
            }
            result
        })
        .map_err(|e| log::warn!("{what}: {e}"))
        .ok()
    }
}

fn system_service<'l>(env: &mut Env<'l>, activity: &JObject, name: &str) -> Result<JObject<'l>, JniError> {
    let name = env.new_string(name)?;
    env.call_method(
        activity,
        jni_str!("getSystemService"),
        jni_sig!("(Ljava/lang/String;)Ljava/lang/Object;"),
        &[JValue::Object(&name)],
    )?
    .l()
}

impl Android {
    /// Platz für Statusleiste, Navigationsleiste und Kameraausschnitt. `content_rect` hilft hier nicht:
    /// ab target 35 reicht die Inhaltsfläche immer bis an den Bildschirmrand.
    fn query_insets(&self) -> Option<Insets> {
        self.with_activity("Systemränder", |env, activity| {
            let manager = env.call_method(activity, jni_str!("getWindowManager"), jni_sig!("()Landroid/view/WindowManager;"), &[])?.l()?;
            let metrics =
                env.call_method(&manager, jni_str!("getCurrentWindowMetrics"), jni_sig!("()Landroid/view/WindowMetrics;"), &[])?.l()?;
            let insets = env.call_method(&metrics, jni_str!("getWindowInsets"), jni_sig!("()Landroid/view/WindowInsets;"), &[])?.l()?;
            let types = env.call_static_method(jni_str!("android/view/WindowInsets$Type"), jni_str!("systemBars"), jni_sig!("()I"), &[])?.i()?
                | env.call_static_method(jni_str!("android/view/WindowInsets$Type"), jni_str!("displayCutout"), jni_sig!("()I"), &[])?.i()?;
            let edges =
                env.call_method(&insets, jni_str!("getInsets"), jni_sig!("(I)Landroid/graphics/Insets;"), &[JValue::Int(types)])?.l()?;
            let mut px = |side: &JNIStr| Ok::<_, JniError>(env.get_field(&edges, side, jni_sig!("I"))?.i()?.max(0) as u32);
            Ok(Insets {
                left: px(jni_str!("left"))?,
                top: px(jni_str!("top"))?,
                right: px(jni_str!("right"))?,
                bottom: px(jni_str!("bottom"))?,
            })
        })
    }

    /// Ab Android 11 blockiert SELinux `getifaddrs` (NETLINK_ROUTE); die lokalen WLAN-/Ethernet-Adressen
    /// liefert offiziell `ConnectivityManager.getLinkProperties`.
    fn query_lan_interfaces(&self) -> Option<Vec<crate::netinfo::Interface>> {
        use std::net::Ipv4Addr;
        // android.net.NetworkCapabilities.TRANSPORT_*
        const TRANSPORT_CELLULAR: i32 = 0;
        const TRANSPORT_WIFI: i32 = 1;
        const TRANSPORT_ETHERNET: i32 = 3;
        const TRANSPORT_VPN: i32 = 4;

        self.with_activity("WLAN-Adressen", |env, activity| {
            let manager = system_service(env, activity, "connectivity")?;
            if manager.is_null() {
                return Ok(Vec::new());
            }
            let mut networks = Vec::new();
            let active = env
                .call_method(&manager, jni_str!("getActiveNetwork"), jni_sig!("()Landroid/net/Network;"), &[])?
                .l()?;
            if !active.is_null() {
                networks.push(active);
            }
            if let Ok(all_val) =
                env.call_method(&manager, jni_str!("getAllNetworks"), jni_sig!("()[Landroid/net/Network;"), &[])
            {
                if let Ok(all_obj) = all_val.l() {
                    if !all_obj.is_null() {
                        if let Ok(arr) = env.cast_local::<JObjectArray<JObject>>(all_obj) {
                            let len = arr.len(env).unwrap_or(0);
                            for i in 0..len {
                                if let Ok(net) = arr.get_element(env, i) {
                                    if !net.is_null() {
                                        networks.push(net);
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if env.exception_check() {
                env.exception_clear();
            }

            let mut out = Vec::new();
            for net in &networks {
                let _ = env.with_local_frame(32, |env| -> Result<(), JniError> {
                    let caps = env
                        .call_method(
                            &manager,
                            jni_str!("getNetworkCapabilities"),
                            jni_sig!("(Landroid/net/Network;)Landroid/net/NetworkCapabilities;"),
                            &[JValue::Object(net)],
                        )?
                        .l()?;
                    if caps.is_null() {
                        return Ok(());
                    }
                    let mut has_transport = |t: i32| -> Result<bool, JniError> {
                        env.call_method(&caps, jni_str!("hasTransport"), jni_sig!("(I)Z"), &[JValue::Int(t)])?.z()
                    };
                    if has_transport(TRANSPORT_VPN)? {
                        return Ok(());
                    }
                    let is_wifi_or_eth = has_transport(TRANSPORT_WIFI)? || has_transport(TRANSPORT_ETHERNET)?;
                    let is_cellular = has_transport(TRANSPORT_CELLULAR)?;

                    let props = env
                        .call_method(
                            &manager,
                            jni_str!("getLinkProperties"),
                            jni_sig!("(Landroid/net/Network;)Landroid/net/LinkProperties;"),
                            &[JValue::Object(net)],
                        )?
                        .l()?;
                    if props.is_null() {
                        return Ok(());
                    }
                    let raw_name = env
                        .call_method(&props, jni_str!("getInterfaceName"), jni_sig!("()Ljava/lang/String;"), &[])?
                        .l()?;
                    let real_name = if raw_name.is_null() {
                        String::new()
                    } else {
                        env.cast_local::<JString>(raw_name)?.try_to_string(env)?
                    };
                    let known_prefix = ["wlan", "swlan", "eth", "en", "wl", "ap", "usb", "rndis"]
                        .iter()
                        .any(|p| real_name.starts_with(p));
                    if !is_wifi_or_eth && (is_cellular || !known_prefix) {
                        return Ok(());
                    }
                    let name = if is_wifi_or_eth || real_name.starts_with("rndis") {
                        "wlan0".to_owned()
                    } else {
                        real_name
                    };

                    let list = env
                        .call_method(&props, jni_str!("getLinkAddresses"), jni_sig!("()Ljava/util/List;"), &[])?
                        .l()?;
                    if list.is_null() {
                        return Ok(());
                    }
                    let count = env.call_method(&list, jni_str!("size"), jni_sig!("()I"), &[])?.i()?.max(0);
                    for idx in 0..count {
                        let link_addr = env
                            .call_method(
                                &list,
                                jni_str!("get"),
                                jni_sig!("(I)Ljava/lang/Object;"),
                                &[JValue::Int(idx)],
                            )?
                            .l()?;
                        if link_addr.is_null() {
                            continue;
                        }
                        let prefix = env
                            .call_method(&link_addr, jni_str!("getPrefixLength"), jni_sig!("()I"), &[])?
                            .i()?;
                        let inet = env
                            .call_method(&link_addr, jni_str!("getAddress"), jni_sig!("()Ljava/net/InetAddress;"), &[])?
                            .l()?;
                        if inet.is_null() {
                            continue;
                        }
                        let host = env
                            .call_method(&inet, jni_str!("getHostAddress"), jni_sig!("()Ljava/lang/String;"), &[])?
                            .l()?;
                        if host.is_null() {
                            continue;
                        }
                        let host_str = env.cast_local::<JString>(host)?.try_to_string(env)?;
                        if let Ok(address) = host_str.parse::<Ipv4Addr>() {
                            let p = prefix.clamp(0, 32) as u32;
                            let mask = if p == 0 { 0 } else { !0u32 << (32 - p) };
                            let netmask = Ipv4Addr::from(mask);
                            let iface = crate::netinfo::Interface { name: name.clone(), address, netmask };
                            if !out.contains(&iface) {
                                out.push(iface);
                            }
                        }
                    }
                    Ok(())
                });
                if env.exception_check() {
                    env.exception_clear();
                }
            }
            Ok(out)
        })
    }
}

impl UiHost for Android {
    fn insets(&self) -> Insets {
        let Some(window) = self.app.native_window() else { return Insets::default() };
        let size = (window.width(), window.height());
        let mut cache = self.insets.lock().unwrap_or_else(|e| e.into_inner());
        // Drehen ändert die Fenstergröße und wirkt sofort; die Abfrage geht an den Systemdienst und wäre je Bild zu teuer.
        match *cache {
            Some(c) if c.window == size && c.at.elapsed() < INSETS_MAX_AGE => c.insets,
            _ => {
                let insets = self.query_insets().unwrap_or_default();
                *cache = Some(CachedInsets { window: size, at: Instant::now(), insets });
                insets
            }
        }
    }

    fn clipboard_text(&self) -> Option<String> {
        self.with_activity("Zwischenablage", |env, activity| {
            let clipboard = system_service(env, activity, "clipboard")?;
            let clip = env.call_method(&clipboard, jni_str!("getPrimaryClip"), jni_sig!("()Landroid/content/ClipData;"), &[])?.l()?;
            if clip.is_null() || env.call_method(&clip, jni_str!("getItemCount"), jni_sig!("()I"), &[])?.i()? == 0 {
                return Ok(None);
            }
            let item = env.call_method(&clip, jni_str!("getItemAt"), jni_sig!("(I)Landroid/content/ClipData$Item;"), &[JValue::Int(0)])?.l()?;
            let text = env
                .call_method(&item, jni_str!("coerceToText"), jni_sig!("(Landroid/content/Context;)Ljava/lang/CharSequence;"), &[JValue::Object(activity)])?
                .l()?;
            if text.is_null() {
                return Ok(None);
            }
            let text = env.call_method(&text, jni_str!("toString"), jni_sig!("()Ljava/lang/String;"), &[])?.l()?;
            let text = env.cast_local::<JString>(text)?;
            Ok(Some(text.try_to_string(env)?))
        })
        .flatten()
    }

    fn set_clipboard_text(&self, text: &str) {
        self.with_activity("Zwischenablage schreiben", |env, activity| {
            let clipboard = system_service(env, activity, "clipboard")?;
            let label = env.new_string("KlipTunnel")?;
            let value = env.new_string(text)?;
            let clip = env
                .call_static_method(
                    jni_str!("android/content/ClipData"),
                    jni_str!("newPlainText"),
                    jni_sig!("(Ljava/lang/CharSequence;Ljava/lang/CharSequence;)Landroid/content/ClipData;"),
                    &[JValue::Object(&label), JValue::Object(&value)],
                )?
                .l()?;
            env.call_method(&clipboard, jni_str!("setPrimaryClip"), jni_sig!("(Landroid/content/ClipData;)V"), &[JValue::Object(&clip)])?.v()
        });
    }

    fn has_camera(&self) -> bool {
        self.has_camera
    }

    fn leave_app(&self) {
        self.with_activity("Zurück", |env, activity| env.call_method(activity, jni_str!("moveTaskToBack"), jni_sig!("(Z)Z"), &[JValue::Bool(true)])?.z());
    }
}

impl Platform for Android {
    fn is_foreground(&self) -> bool {
        // Das Fenster existiert genau zwischen onStart und onStop.
        self.app.native_window().is_some()
    }

    fn has_focus(&self) -> bool {
        self.with_activity("Fokus", |env, activity| env.call_method(activity, jni_str!("hasWindowFocus"), jni_sig!("()Z"), &[])?.z()).unwrap_or(false)
    }

    fn network_id(&self) -> Option<i64> {
        self.with_activity("Netzwerk", |env, activity| {
            let manager = system_service(env, activity, "connectivity")?;
            let network = env.call_method(&manager, jni_str!("getActiveNetwork"), jni_sig!("()Landroid/net/Network;"), &[])?.l()?;
            if network.is_null() {
                return Ok(None);
            }
            env.call_method(&network, jni_str!("getNetworkHandle"), jni_sig!("()J"), &[])?.j().map(Some)
        })
        .flatten()
    }

    fn lan_hosts(&self) -> Vec<std::net::Ipv4Addr> {
        let mut ifaces = self.query_lan_interfaces().unwrap_or_default();
        ifaces.extend(crate::netinfo::interfaces());
        crate::netinfo::lan_hosts(&ifaces)
    }

    fn has_camera_permission(&self) -> bool {
        self.with_activity("Kamerafreigabe", |env, activity| {
            let name = env.new_string(CAMERA_PERMISSION)?;
            Ok(env.call_method(activity, jni_str!("checkSelfPermission"), jni_sig!("(Ljava/lang/String;)I"), &[JValue::Object(&name)])?.i()? == 0)
        })
        .unwrap_or(false)
    }

    fn request_camera_permission(&self) {
        self.with_activity("Kamerafreigabe anfordern", |env, activity| {
            let name = env.new_string(CAMERA_PERMISSION)?;
            let names = JObjectArray::<JString>::new(env, 1, &name)?;
            env.call_method(
                activity,
                jni_str!("requestPermissions"), jni_sig!("([Ljava/lang/String;I)V"),
                &[JValue::Object(&names), JValue::Int(PERMISSION_REQUEST_CODE)],
            )?
            .v()
        });
    }

    fn start_camera(
        &self,
        mut on_frame: Box<dyn FnMut(CameraFrame) + Send>,
        on_error: Box<dyn FnOnce(String) + Send>,
    ) -> Result<Camera, String> {
        let scanner = CameraScanner::start(
            move |f| {
                on_frame(CameraFrame {
                    width: f.width as usize,
                    height: f.height as usize,
                    data: f.data,
                    rotation_degrees: f.rotation_degrees.into(),
                });
            },
            move |e| on_error(e.to_string()),
        )
        .map_err(|e| e.to_string())?;
        Ok(Box::new(scanner))
    }

    fn pick_image(&self, done: Box<dyn FnOnce(PickResult<Vec<u8>>) + Send>) {
        wg_config::pick_qr_image(done);
    }

    fn pick_conf(&self, done: Box<dyn FnOnce(PickResult<PickedConf>) + Send>) {
        wg_config::pick_conf_file(done);
    }

    fn pick_gcode(&self, done: Box<dyn FnOnce(PickResult<PickedGcode>) + Send>) {
        wg_config::pick_gcode_file(done);
    }

    fn pick_lang(&self, done: Box<dyn FnOnce(PickResult<PickedLang>) + Send>) {
        wg_config::pick_lang_file(done);
    }

    fn system_language(&self) -> Option<String> {
        self.with_activity("Sprache", |env, _| {
            let locale = env
                .call_static_method(jni_str!("java/util/Locale"), jni_str!("getDefault"), jni_sig!("()Ljava/util/Locale;"), &[])?
                .l()?;
            if locale.is_null() {
                return Ok(None);
            }
            let lang = env.call_method(&locale, jni_str!("getLanguage"), jni_sig!("()Ljava/lang/String;"), &[])?.l()?;
            if lang.is_null() {
                return Ok(None);
            }
            let lang = env.cast_local::<JString>(lang)?;
            Ok(Some(lang.try_to_string(env)?))
        })
        .flatten()
    }
}
