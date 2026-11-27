# RedesCall

Videollamada sobre UDP con tres modos de transmisión: Client-to-Server, Unicast (P2P) y Broadcast.

| Carpeta | Contenido |
|---|---|
| `redes-core/` | Backend de red: protocolo, fragmentación, sockets, cámara, audio |
| `redes-server/` | Servidor central que reenvía los flujos |
| `redes-cli/` | Cliente de pruebas sin interfaz |
| `redes-rust/` | Interfaz gráfica (egui) |
| `tools/wireshark/` | Disector Lua del protocolo |
| `docs/` | Plan del backend y guía de uso |

```bash
cargo build --release
cargo test -p redes-core
```

Ver [docs/BACKEND.md](docs/BACKEND.md).
