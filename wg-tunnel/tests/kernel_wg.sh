#!/bin/bash
# Prüft wg-tunnel gegen das WireGuard des Linux-Kernels. Braucht root, ip, wg, tc und python3.
# Alles läuft in einem eigenen Netzwerk-Namespace; am Rechner selbst wird nichts verändert.
# Aufruf: kernel_wg.sh <pfad-zu-wg_probe>
set -u
PROBE=$(realpath "${1:?Pfad zu examples/wg_probe fehlt}")
if [ "${KERNEL_WG_INNER:-}" != 1 ]; then
    exec env KERNEL_WG_INNER=1 unshare -n -- "$0" "$PROBE"
fi
[ "$(readlink /proc/self/ns/net)" != "$(readlink /proc/1/ns/net)" ] || { echo "nicht im eigenen Namespace"; exit 2; }

T=$(mktemp -d); FAILED=0; PIDS=()
trap 'kill "${PIDS[@]}" 2>/dev/null; rm -rf "$T"' EXIT

ip link set lo up
ip addr add 192.0.2.1/32 dev lo
ip link add wg0 type wireguard || { echo "Kernel ohne WireGuard"; exit 2; }
umask 077
for n in server client; do wg genkey | tee "$T/$n.key" | wg pubkey > "$T/$n.pub"; done
wg genpsk > "$T/psk"
CPUB=$(cat "$T/client.pub")
wg set wg0 listen-port 51820 private-key "$T/server.key" peer "$CPUB" allowed-ips 10.99.0.2/32
ip addr add 10.99.0.1/24 dev wg0
ip link set wg0 mtu 1420 up

cat > "$T/server.py" <<'PY'
import http.server, os, socketserver, threading, zlib
BLOCK = os.urandom(1 << 20)
class H(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    def log_message(self, *a): pass
    def do_GET(self):
        n = int(self.path.strip("/") or 0); s = 1; left = n
        while left: c = min(left, len(BLOCK)); s = zlib.adler32(BLOCK[:c], s); left -= c
        self.send_response(200); self.send_header("Content-Length", str(n)); self.send_header("X-Adler", str(s)); self.end_headers()
        while n: c = min(n, len(BLOCK)); self.wfile.write(BLOCK[:c]); n -= c
    def do_PUT(self):
        left = int(self.headers["Content-Length"]); s = 1
        while left:
            b = self.rfile.read1(min(left, 1 << 16))
            if not b: return
            s = zlib.adler32(b, s); left -= len(b)
        self.send_response(200); self.send_header("Content-Length", "0"); self.send_header("X-Adler", str(s)); self.end_headers()
class E(socketserver.StreamRequestHandler):
    def handle(self):
        for line in self.rfile: self.wfile.write(line)
class S(socketserver.ThreadingTCPServer): allow_reuse_address = True; daemon_threads = True; request_queue_size = 128
threading.Thread(target=S(("10.99.0.1", 7), E).serve_forever, daemon=True).start()
S(("10.99.0.1", 80), H).serve_forever()
PY
python3 "$T/server.py" & PIDS+=($!)
for _ in $(seq 50); do ss -ltn | grep -q '10.99.0.1:80 ' && break; sleep 0.1; done

probe() {
    timeout 120 "$PROBE" key="$(cat "$T/client.key")" addr=10.99.0.2/32 peer="$(cat "$T/server.pub")" \
        endpoint="${ENDPOINT:-127.0.0.1:51820}" allowed=10.99.0.0/24 "${OPTS[@]}" -- "$@"
}
OPTS=()
check() { # check <Titel> <Befehl …>
    local title=$1 out; shift
    if out=$("$@" 2>&1); then printf 'OK      %-34s %s\n' "$title" "$(echo $out)"
    else printf 'FEHLER  %-34s %s\n' "$title" "$(echo $out)"; FAILED=1; fi
}
refuse() { # refuse <Titel> <erwarteter Text> <Befehl …>: muss mit diesem Fehler scheitern
    local title=$1 want=$2 out; shift 2
    if out=$("$@" 2>&1) || ! grep -q "$want" <<< "$out"; then printf 'FEHLER  %-34s %s\n' "$title" "$(echo $out)"; FAILED=1
    else printf 'OK      %-34s abgelehnt: %s\n' "$title" "$(echo $out)"; fi
}

echo "== Loopback ohne Störung =="
check "HTTP-GET klein"            probe get 10.99.0.1 80 /1000
check "Verbindungsaufbau"         probe ping 10.99.0.1 80 5
check "GET 200 MB"                probe get 10.99.0.1 80 /200000000
check "PUT 200 MB"                probe put 10.99.0.1 80 /x 200000000
check "32 parallele GETs je 2 MB" probe many 10.99.0.1 80 /2000000 32
refuse "geschlossener Port" "lehnt die Verbindung ab" probe get 10.99.0.1 81 /

echo "== PSK und MTU =="
wg set wg0 peer "$CPUB" preshared-key "$T/psk"
refuse "Kernel verlangt PSK, App ohne" "kein Handshake" probe get 10.99.0.1 80 /1000
OPTS=(psk="$(cat "$T/psk")")
check "mit PSK, GET 20 MB"        probe get 10.99.0.1 80 /20000000
OPTS+=(mtu=1280)
check "mit PSK, MTU 1280, PUT 20 MB" probe put 10.99.0.1 80 /x 20000000
wg set wg0 peer "$CPUB" preshared-key /dev/null
OPTS=()

echo "== Netzwechsel: Quelladresse verschwindet (wie WLAN → Mobilfunk) =="
ip addr add 10.1.0.2/32 dev lo; ip addr add 10.2.0.2/32 dev lo
ip route change local 192.0.2.1 dev lo src 10.1.0.2 table local
(ENDPOINT=192.0.2.1:51820 probe watch 10.99.0.1 7 14 > "$T/watch" 2>&1; echo "exit=$?" >> "$T/watch") & W=$!
sleep 4; BEFORE=$(wg show wg0 endpoints | cut -f2)
ip route change local 192.0.2.1 dev lo src 10.2.0.2 table local; ip addr del 10.1.0.2/32 dev lo
sleep 5; AFTER=$(wg show wg0 endpoints | cut -f2)
wait $W
check "Echo läuft weiter ($BEFORE → $AFTER)" bash -c "grep -q exit=0 $T/watch && [ '${AFTER%:*}' = 10.2.0.2 ] && grep '^ok' $T/watch || { cat $T/watch; false; }"

echo "== Kernel-WireGuard startet neu (Sitzung weg) =="
(probe watch 10.99.0.1 7 10 > "$T/watch" 2>&1; echo "exit=$?" >> "$T/watch") & W=$!
sleep 3
wg set wg0 peer "$CPUB" remove; wg set wg0 peer "$CPUB" allowed-ips 10.99.0.2/32
wait $W
check "Echo läuft weiter" bash -c "grep -q exit=0 $T/watch && grep '^ok' $T/watch || { cat $T/watch; false; }"

if tc qdisc add dev lo root netem delay 25ms 2>/dev/null; then
    netem() { tc qdisc change dev lo root netem "$@"; echo "== netem je Richtung: $* =="; }
    run() {
        check "Verbindungsaufbau"  probe ping 10.99.0.1 80 3
        check "GET $1 Bytes"       probe get 10.99.0.1 80 "/$1"
        check "PUT $1 Bytes"       upload "$1"
    }
    upload() { # auch das Datenvolumen zählt: höchstens 25 % mehr als die Nutzdaten
        local out; out=$(probe put 10.99.0.1 80 /x "$1") || { echo "$out"; return 1; }
        echo "$out"
        grep -oP 'mehraufwand=\K[0-9.]+' <<< "$out" | awk '{ exit !($1 <= 25) }'
    }
    netem delay 25ms limit 10000;                     run 20000000
    netem delay 25ms 5ms 25% loss 1% limit 10000;     run 5000000
    netem delay 40ms 15ms loss 3% limit 10000;        run 3000000
    netem delay 20ms rate 20mbit limit 100;           run 10000000
    check "16 parallele GETs je 500 kB" probe many 10.99.0.1 80 /500000 16
    netem delay 30ms rate 2mbit limit 40;             run 2000000
    tc qdisc del dev lo root
else
    echo "netem nicht verfügbar, Verlust/Verzögerung nicht geprüft"
fi
wg show wg0 | sed -n '/peer/,$p' | sed 's/peer: .*/peer: …/'
[ $FAILED = 0 ] && echo "ALLES OK" || echo "ES GAB FEHLER"
exit $FAILED
