# Plan del backend de red (Integrante 1: André)

## 1. Decisiones de arquitectura

| Tema | Opciones | Decisión | Motivo |
|---|---|---|---|
| Lenguaje | Python (cv2 + socket) / Rust | **Rust** | La interfaz (`redes-rust/`, egui) ya está en Rust. Un backend en Rust se enlaza como librería en el mismo binario: sin IPC, sin dos runtimes, y con hilos reales para captura y red. |
| Captura de video | OpenCV (`opencv` crate) / `nokhwa` | **nokhwa** | `opencv-rust` exige OpenCV + libclang instalados en cada máquina (en Windows es difícil). `nokhwa` usa V4L2 en Linux y Media Foundation en Windows sin dependencias externas. |
| Compresión de video | JPEG por frame (MJPEG) / H.264 | **JPEG por frame** | Cada frame es independiente: si se pierde un paquete UDP solo se pierde ese frame y el siguiente se ve bien. Es lo que pide el enunciado y es fácil de mostrar en Wireshark. |
| Audio | `cpal` PCM 16 kHz mono | **cpal** | Multiplataforma (ALSA/Pulse/WASAPI). 20 ms = 640 bytes, un solo datagrama. |
| Fragmentación | Por MTU | **Carga útil de 1200 B + cabecera de 20 B** | 1220 + 8 (UDP) + 20 (IP) = 1248 < 1500 de MTU Ethernet, con margen para VPN/VirtualBox NAT. Así no hay fragmentación IP. |
| Sockets | `std::net` / `socket2` | **socket2** al crear, luego `std::net::UdpSocket` | Hace falta `SO_REUSEADDR`/`SO_REUSEPORT` (dos clientes en broadcast en la misma máquina), `SO_BROADCAST` y búferes de recepción grandes. |
| Concurrencia | async (tokio) / hilos | **Hilos + canales** | Pocos flujos y bloqueos simples; egui pinta en su propio hilo y solo lee el último frame. |

## 2. Estructura del repositorio

```
Cargo.toml            workspace
redes-core/           librería: protocolo, fragmentación, transporte, captura, motor de llamada
redes-server/         binario: servidor central (Client-to-Server), reenvía entre clientes
redes-cli/            binario: cliente sin interfaz para pruebas, estrés y prueba de concepto
redes-rust/           interfaz de Julio (egui). Usará redes-core::CallEngine
tools/wireshark/      disector Lua para ver el protocolo RedesCall en Wireshark
```

## 3. Protocolo RedesCall (sobre UDP)

Cabecera fija de 20 bytes, big-endian:

```
 0      2   3   4        8        12     14     16       20
 +------+---+---+--------+--------+------+------+--------+-----------
 |magic |ver|typ|sender  | seq    |frag  |frag  |timestamp| payload...
 |0x5243| 1 |   |id (u32)| (u32)  |idx   |count | ms (u32)| (<=1200 B)
 +------+---+---+--------+--------+------+------+--------+-----------
```

| type | Nombre | Payload |
|---|---|---|
| 1 | VIDEO | fragmento de un JPEG; `seq` = id de frame |
| 2 | AUDIO | PCM i16 LE, 16 kHz mono, 20 ms |
| 10 | JOIN | nombre de usuario (UTF-8) |
| 11 | JOIN_ACK | número de pares conectados (u16) |
| 12 | LEAVE | vacío |
| 13 | HEARTBEAT | nombre de usuario |

* **Reensamblado:** el receptor junta fragmentos por `(sender, seq)`. Un frame incompleto se descarta pasados 500 ms o cuando llega uno más nuevo con 3 frames de distancia. No hay retransmisión (como en videollamadas reales: un frame tarde no sirve).
* **Keepalive:** cada cliente manda HEARTBEAT cada segundo; el servidor elimina a quien no da señales en 5 s.
* **Broadcast:** el emisor también recibe sus propios paquetes; se filtran por `sender_id`.

## 4. Modos de transmisión

| Modo | Envío | Recepción |
|---|---|---|
| Client-to-Server | `server_ip:5005` | lo que reenvía el servidor (de cualquier otro cliente) |
| Unicast P2P | `peer_ip:peer_port` | puerto local fijo |
| Broadcast | `255.255.255.255:port` (o la de la subred, ej. `192.168.1.255`) | `0.0.0.0:port` |

## 5. Fases

1. **Prueba de concepto**: `redes-cli poc-listen` / `redes-cli poc-send` (un datagrama de texto).
2. **Núcleo**: protocolo + fragmentación (con tests), servidor, los tres modos, captura de cámara y audio.
3. **Integración con la interfaz**: `CallEngine` expone `latest_remote_frames()`, `latest_local_frame()`, `poll_logs()`, `set_muted()`, `set_camera_enabled()`, `stats()` y se cierra con `hangup()`.
4. **Pruebas**: `redes-cli --test-pattern` (no necesita cámara, sirve en VMs), estadísticas de paquetes y frames perdidos, capturas de Wireshark con el disector.
