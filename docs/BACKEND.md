# Backend de red: guía de uso

El diseño y las decisiones están en [PLAN_BACKEND.md](PLAN_BACKEND.md).

## Compilar

```bash
cargo build --release
```

Genera `target/release/redes-server`, `redes-cli` y `redes-rust` (la interfaz).
En Windows son `.exe`. En Linux hace falta `alsa-lib` (audio); la cámara usa V4L2 sin librerías extra.

Si se compila en una VM sin cámara ni audio: `cargo build --release -p redes-cli --no-default-features`
y usar `--test-pattern`.

## Fase 1: prueba de concepto UDP

```bash
# Máquina A
redes-cli poc-listen --port 5005
# Máquina B
redes-cli poc-send 192.168.1.10:5005 "hola"
redes-cli poc-send 192.168.1.255:5005 "hola a todos" --broadcast
```

## Los tres modos

```bash
# Client-to-Server
redes-server --port 5005                                   # en la VM servidor
redes-cli call --mode server --target 192.168.1.50 --name Andre
redes-cli call --mode server --target 192.168.1.50 --name Julio

# Unicast P2P (cada uno apunta al otro)
redes-cli call --mode unicast --target 192.168.1.20:5005   # en 192.168.1.10
redes-cli call --mode unicast --target 192.168.1.10:5005   # en 192.168.1.20

# Broadcast (todos en el mismo puerto)
redes-cli call --mode broadcast --target 192.168.1.255:5005
```

Opciones útiles: `--test-pattern` (sin cámara), `--no-audio`, `--no-playback`, `--fps 10`,
`--quality 40`, `--width 320`, `--duration 30`, `--save-dir capturas` (guarda el último frame recibido).
Cada segundo se imprime una línea `[STATS]` con kB/s, paquetes/s, fps enviados y recibidos y frames perdidos.
Sirve para las pruebas de estrés (por ejemplo subir `--fps 30 --quality 90` y ver cuándo empiezan las pérdidas).

En la misma máquina, para unicast se usan puertos distintos:
`--local-port 6001 --target 127.0.0.1:6002` y `--local-port 6002 --target 127.0.0.1:6001`.

## Firewall y VMs

* **Linux con ufw**: la política por defecto descarta los broadcasts entrantes. `sudo ufw allow 5005/udp`.
  Sin esto, unicast por loopback funciona pero broadcast no llega.
* **Windows**: la primera vez que se ejecuta, Windows Firewall pregunta; marcar "Redes privadas".
  O bien: `netsh advfirewall firewall add rule name="RedesCall" dir=in action=allow protocol=UDP localport=5005`.
* **VirtualBox**: usar adaptador en **modo puente (bridged)** o **red interna**. Con NAT las VMs no se ven
  entre sí y el broadcast no sale de la VM.

## Wireshark

```bash
wireshark -X lua_script:tools/wireshark/redescall.lua
```

Filtros: `redescall`, `redescall.type == 1` (video), `redescall.frag_count > 1`, `redescall.type == 10` (JOIN).
La columna Info muestra `VIDEO id=... seq=42 frag 3/18 (1200 B)`.
Para capturar en la misma máquina, usar la interfaz `lo` (Loopback).

## Integración con la interfaz

`redes-rust/src/ui.rs` usa `redes_core::CallEngine` directamente (se eliminó el `NetworkManager` de prueba):

| Control | Qué hace |
|---|---|
| Usuario | nombre que ven los demás (lo enviará el login cuando exista la base de datos) |
| Modo / IP / Puerto | Client-to-Server: IP y puerto del servidor. Unicast: IP y puerto del otro cliente, más el puerto local. Broadcast: dirección de difusión (`255.255.255.255` o `x.x.x.255`) |
| Iniciar Transmisión | `CallEngine::start`; los campos se bloquean mientras dura la llamada |
| Mute Mic / Apagar Cam | `set_muted` / `set_camera_enabled`, también a mitad de llamada |
| Colgar | `hangup()`: envía LEAVE y escribe el resumen de paquetes en la consola. Cerrar la ventana también cuelga |
| Recuadro izquierdo | video del primer participante remoto |
| Recuadro derecho | vista previa de la cámara local |
| Estado de Sockets | kB/s enviados y recibidos, fragmentos por frame, frames perdidos y participantes |

Prueba rápida en una sola máquina:

```bash
target/release/redes-server &
target/release/redes-cli call --mode server --target 127.0.0.1 --test-pattern --name Prueba &
target/release/redes-rust      # modo Client-to-Server, 127.0.0.1, 5005 -> Iniciar Transmisión
```

Para la base de datos (historial de llamadas), antes de `hangup()` se pueden leer `engine.peers()`
(nombre, id e IP:puerto de cada participante), `engine.stats()` y `engine.mode()`.
