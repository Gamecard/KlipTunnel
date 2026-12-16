# KlipTunnel

Android-App zur Steuerung eines 3D-Druckers mit Klipper und Moonraker, im Heimnetz oder von unterwegs durch einen
WireGuard-Tunnel. Der Tunnel läuft nur in der App: Android zeigt kein VPN an, andere Apps benutzen ihn nicht, und ein
schon laufendes VPN bleibt bestehen. Komplett in Rust geschrieben und mit Cargo gebaut, ohne Gradle, Java oder Kotlin
im Projekt.

![Dashboard, Kamerabild und WireGuard-Verbindung](bilder/app.png)

## English Overview

**KlipTunnel** is an Android app for controlling Klipper/Moonraker 3D printers on your local Wi-Fi or remotely through a built-in **userspace WireGuard tunnel**. Because the tunnel runs entirely inside the app (`boringtun` + `smoltcp`), it does not register a system-wide Android VPN, leaves other apps untouched, and works alongside an already active VPN. Written in 100% Rust (`egui`, `cargo-apk`) with no Gradle, Java, or Kotlin.

- **Features:** Live print dashboard & temperature charts, dedicated **Emergency Stop** over its own connection, MJPEG webcam viewer with frame-rate limiter (`1` / `2` / `5` / `15` / `Max` fps) to save mobile data, G-code console & macros, and direct G-code upload/print.
- **Connection:** Automatic printer discovery on local Wi-Fi and through the WireGuard tunnel, WireGuard profile import via QR code, image, `.conf` file, or text, standalone handshake test, and automatic reconnect across Wi-Fi and mobile networks.
- **Languages & Requirements:** Built-in **English and German** UI (plus custom `.lang` translation files loadable in-app). Requires **Android 16+** on 64-bit ARM (`arm64-v8a`) — signed APKs are available under [Releases](https://github.com/Gamecard/KlipTunnel/releases).

## Funktionen

- **Dashboard:** Druckfortschritt, Schicht, Restzeit, Pause, Fortsetzen, Abbrechen, Temperaturen mit Verlauf und
  Vorgaben für PLA, PETG und ABS/ASA, Referenzfahrt, Verfahren, Geschwindigkeit, Fluss und Lüfter
- **NOT-AUS:** auf jeder Seite oben rechts, mit Rückfrage. Er geht über eine eigene Verbindung und wartet deshalb nicht
  auf einen laufenden Befehl.
- **Webcam:** MJPEG-Bild, Bildrate begrenzbar (1 / 2 / 5 / 15 / Max Bilder/s, spart bei niedrigen Raten per
  Einzelbild-Abruf Datenvolumen im Mobilfunk), spiegelbar, mehrere Kameras
- **Konsole und Makros:** G-Code senden, Ausgaben lesen, Makros mit ihren Parametern starten
- **Dateien:** G-Code vom Handy hochladen, auf Wunsch gleich drucken, vorhandene Dateien starten
- **Verbindung:** sucht Drucker im WLAN und durch den WireGuard-Tunnel, prüft WireGuard-Profile unabhängig per
  Handshake, importiert Profile per QR-Code, Bild, `.conf`-Datei oder Text und verbindet sich nach Netzwechsel oder
  Standby selbst neu, auch beim Wechsel zwischen WLAN und Mobilfunk
- **Sprachen:** Deutsch und Englisch eingebaut (`translations/de.lang` und `translations/en.lang`), eigene
  Übersetzungsdateien lassen sich direkt in der App laden

Die App läuft ab Android 16 auf Geräten mit 64-Bit-ARM-Prozessor.

## Einrichten

**Im Heimnetz:** Unter „Verbindung“ auf „Drucker im WLAN suchen“ tippen und den gefundenen Drucker wählen – oder die
IP-Adresse selbst eintragen, speichern und verbinden. Der Port ist fast immer
7125, das ist der Port von Moonraker, dem Dienst zwischen Klipper und der App. Meldet die
App „Moonraker verweigert den Zugriff“, fehlt der Adressbereich des Handys in der Datei `moonraker.conf` unter
`[authorization]` bei `trusted_clients`; durch den Tunnel ist das der Adressbereich von WireGuard. Stattdessen lässt sich
auch der API-Schlüssel von Moonraker eintragen.

**Von unterwegs:** Zu Hause muss ein WireGuard-Server laufen, zum Beispiel im Router oder auf einem Raspberry Pi. Dort
einen neuen Zugang für das Handy anlegen. Der Server gibt ihn als QR-Code oder als `.conf`-Datei aus.

1. Unter „Verbindung“ den QR-Code scannen, ein Bild davon öffnen, die `.conf`-Datei über „Datei öffnen“ laden oder ihren
   Text einfügen. Beim Scannen vom
   Monitor das Handy so nah halten, dass der Code den Rahmen füllt. Auch farbige Codes mit runden Punkten und Logo,
   wie sie manche Router anzeigen, werden gelesen.
2. Direkt unter dem Profil lässt sich der Tunnel mit „WireGuard-Verbindung prüfen“ unabhängig vom Drucker testen.
3. Oben auf „Verbinden“ tippen – die App sucht den Drucker automatisch durch den Tunnel (oder unten die IP-Adresse des
   Druckers im Heimnetz eintragen, speichern und verbinden).

In der Konfiguration muss `AllowedIPs` diese Adresse enthalten, zum Beispiel `192.168.1.0/24`. Den Zugang nur auf einem
Gerät benutzen: Zwei Geräte mit demselben Schlüssel werfen sich gegenseitig aus der Verbindung.

Profile und Schlüssel liegen im privaten Speicher der App und sind vom Android-Backup ausgenommen.

## Eigene Übersetzung schreiben

Alle Texte der App liegen als einfache Textdateien (`schluessel = Text`) unter [`translations/de.lang`](translations/de.lang)
und [`translations/en.lang`](translations/en.lang). Zum Erstellen einer eigenen Übersetzung:

1. `translations/de.lang` oder `translations/en.lang` kopieren (oder in der App unter „Verbindung“ → „App & Sprache“ auf
   „Vorlage kopieren“ tippen).
2. `meta.code` und `meta.name` anpassen und die Texte rechts vom `=` übersetzen. Platzhalter wie `{0}`, `{1}` beibehalten;
   fehlende Einträge fallen automatisch auf Englisch bzw. Deutsch zurück.
3. Die Datei (`.lang`, `.txt`, `.ini` oder `.toml`) auf dem Handy unter „Verbindung“ → „App & Sprache“ →
   „Sprachdatei laden“ auswählen.

## Selbst bauen

### Voraussetzungen

- Rust über `rustup`
- Android-SDK mit `platform-tools`, `build-tools;36.0.0`, `platforms;android-35` und `ndk;30.0.16248370`
  (ältere NDKs kennen API 36 nicht)
- JDK 21. Das Crate `robius-file-picker` übersetzt beim Bauen eine eigene Hilfsklasse für die Dateiauswahl von
  Android; mit JDK 27 bricht das ab.

```sh
rustup target add aarch64-linux-android
cargo install cargo-apk

export ANDROID_HOME=~/Android
export ANDROID_NDK_ROOT=$ANDROID_HOME/ndk/30.0.16248370
export ANDROID_PLATFORM=android-35
export ANDROID_BUILD_TOOLS_VERSION=36.0.0
export JAVA_HOME=/usr/lib/jvm/java-21-openjdk
```

### Bauen und installieren

Android nimmt nur signierte APKs an. Den Schlüssel einmal anlegen und außerhalb des Projekts aufbewahren;
Updates lassen sich nur mit demselben Schlüssel installieren.

```sh
keytool -genkeypair -keystore ~/release.jks -alias app -keyalg RSA -keysize 4096 -validity 10000

export CARGO_APK_RELEASE_KEYSTORE=~/release.jks
export CARGO_APK_RELEASE_KEYSTORE_PASSWORD=…

cd app-main
cargo apk build --release
adb install -r ../target/release/apk/klipper_remote.apk
```

Aus dem Wurzelordner geht es mit `cargo apk build --release -p klipper_remote`.

### Prüfen

`ring` enthält Assembler und braucht auch für `cargo check` den Compiler des NDK:

```sh
BIN=$ANDROID_NDK_ROOT/toolchains/llvm/prebuilt/linux-x86_64/bin
export CC_aarch64_linux_android=$BIN/aarch64-linux-android36-clang
export AR_aarch64_linux_android=$BIN/llvm-ar

cargo check --workspace --target aarch64-linux-android
cargo test --workspace
```

Ohne Drucker testen: Der Simulator verhält sich wie Moonraker, mit Druckablauf, Dateien und Kamerabild.

```sh
cargo run -p moonraker-client --example mock_moonraker -- --listen 0.0.0.0:7125 --webcam-port 8080
```

In der App die IP des Rechners eintragen und als Webcam-URL `http://<IP>:8080/?action=stream`.

### Aufbau

| Crate | Aufgabe |
|---|---|
| `app-main` | `android_main`, Lebenszyklus, JNI-Zugriffe, Engine zwischen Oberfläche und Netzwerk |
| `core-types` | Gemeinsame Typen und Schnittstellen (`Connector`, `HybridStream`, Telemetrie, Befehle) |
| `wg-tunnel` | WireGuard (`boringtun`) und TCP/IP (`smoltcp`) im App-Prozess |
| `wg-config` | `.conf`-Parser, QR-Erkennung (`rxing` und `rqrr`), Kamera, Dateiauswahl, Profilspeicher |
| `moonraker-client` | WebSocket, HTTP, Upload, Kamerabild und Druckersuche |
| `printer-ui` | Oberfläche mit `egui` |

## Lizenz

GPL-3.0-or-later, siehe [LICENSE](LICENSE).
