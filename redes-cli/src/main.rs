//! Cliente de línea de comandos de RedesCall: prueba de concepto, llamadas sin interfaz
//! y pruebas de estrés. Ejecuta `redes-cli help` para ver el uso.

use redes_core::protocol::DEFAULT_PORT;
use redes_core::transport::bind_udp;
use redes_core::{CallConfig, CallEngine, Mode, ModeKind, VideoSourceKind};
use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, ToSocketAddrs};
use std::path::PathBuf;
use std::time::{Duration, Instant};

const HELP: &str = "\
redes-cli: cliente de pruebas de RedesCall

PRUEBA DE CONCEPTO (Fase 1)
  redes-cli poc-listen [--port 5005]
  redes-cli poc-send <ip[:puerto]> [mensaje] [--broadcast]

LLAMADA SIN INTERFAZ
  redes-cli call --mode <server|unicast|broadcast> [opciones]
    --target <ip[:puerto]>  servidor (server), par remoto (unicast) o
                            dirección de difusión (broadcast, por defecto 255.255.255.255)
    --local-port <n>        puerto local (unicast: por defecto 5005; server: efímero)
    --name <usuario>        nombre que ven los demás
    --test-pattern          usar patrón de prueba en vez de la cámara
    --camera <n>            índice de cámara (por defecto 0)
    --no-video              no enviar video
    --no-audio              no enviar audio (micrófono)
    --no-playback           no reproducir audio recibido
    --fps <n>               frames por segundo enviados (15)
    --quality <1-100>       calidad JPEG (60)
    --width <px>            ancho máximo del video (640)
    --duration <seg>        colgar automáticamente
    --save-dir <dir>        guardar el último frame recibido de cada par cada 2 s

OTROS
  redes-cli list-cameras

Ejemplos (misma máquina):
  redes-server
  redes-cli call --mode server --target 127.0.0.1 --test-pattern --name A
  redes-cli call --mode server --target 127.0.0.1 --test-pattern --name B --save-dir captures

  redes-cli call --mode unicast --local-port 6001 --target 127.0.0.1:6002 --test-pattern
  redes-cli call --mode unicast --local-port 6002 --target 127.0.0.1:6001 --test-pattern
";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let res = match args.first().map(String::as_str) {
        Some("poc-listen") => poc_listen(&args[1..]),
        Some("poc-send") => poc_send(&args[1..]),
        Some("call") => call(&args[1..]),
        Some("list-cameras") => list_cameras(),
        _ => {
            print!("{HELP}");
            Ok(())
        }
    };
    if let Err(e) = res {
        eprintln!("Error: {e}");
        std::process::exit(1);
    }
}

fn bad(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg.into())
}

fn value<'a>(args: &'a [String], i: &mut usize, flag: &str) -> io::Result<&'a str> {
    *i += 1;
    args.get(*i).map(String::as_str).ok_or_else(|| bad(format!("{flag} necesita un valor")))
}

fn num<T: std::str::FromStr>(s: &str, flag: &str) -> io::Result<T> {
    s.parse().map_err(|_| bad(format!("valor inválido para {flag}: {s}")))
}

/// "1.2.3.4", "1.2.3.4:6000" o "host:puerto" → SocketAddr (puerto por defecto 5005).
fn parse_target(s: &str) -> io::Result<SocketAddr> {
    if let Ok(ip) = s.parse::<Ipv4Addr>() {
        return Ok(SocketAddrV4::new(ip, DEFAULT_PORT).into());
    }
    let with_port = if s.contains(':') { s.to_string() } else { format!("{s}:{DEFAULT_PORT}") };
    with_port
        .to_socket_addrs()?
        .find(|a| a.is_ipv4())
        .ok_or_else(|| bad(format!("no se pudo resolver {s}")))
}

// ---------------------------------------------------------------- Fase 1

fn poc_listen(args: &[String]) -> io::Result<()> {
    let mut port = DEFAULT_PORT;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--port" => port = num(value(args, &mut i, "--port")?, "--port")?,
            o => return Err(bad(format!("argumento desconocido {o}"))),
        }
        i += 1;
    }
    let sock = bind_udp(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port).into(), false, true)?;
    println!("Escuchando UDP en 0.0.0.0:{port} (Ctrl+C para salir)...");
    let mut buf = [0u8; 2048];
    loop {
        let (n, from) = sock.recv_from(&mut buf)?;
        println!("{n} bytes de {from}: {}", String::from_utf8_lossy(&buf[..n]));
        let reply = format!("ACK de {} ({n} bytes recibidos)", sock.local_addr()?);
        sock.send_to(reply.as_bytes(), from)?;
    }
}

fn poc_send(args: &[String]) -> io::Result<()> {
    let mut target = None;
    let mut msg = String::from("Hola desde RedesCall (UDP)");
    let mut broadcast = false;
    for a in args {
        match a.as_str() {
            "--broadcast" => broadcast = true,
            _ if target.is_none() => target = Some(parse_target(a)?),
            _ => msg = a.clone(),
        }
    }
    let target = target.ok_or_else(|| bad("falta el destino ip[:puerto]"))?;
    let sock = bind_udp(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0).into(), broadcast, false)?;
    sock.set_read_timeout(Some(Duration::from_secs(2)))?;
    let t0 = Instant::now();
    sock.send_to(msg.as_bytes(), target)?;
    println!("Enviados {} bytes a {target} desde {}", msg.len(), sock.local_addr()?);
    let mut buf = [0u8; 2048];
    loop {
        match sock.recv_from(&mut buf) {
            Ok((n, from)) => println!(
                "Respuesta de {from} en {:.2} ms: {}",
                t0.elapsed().as_secs_f64() * 1000.0,
                String::from_utf8_lossy(&buf[..n])
            ),
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {
                println!("(sin más respuestas en 2 s)");
                return Ok(());
            }
            Err(e) => return Err(e),
        }
        if !broadcast {
            return Ok(());
        }
    }
}

// ---------------------------------------------------------------- Llamada

fn call(args: &[String]) -> io::Result<()> {
    let mut kind = None;
    let mut target = None;
    let mut local_port = None;
    let mut name = None;
    let mut source = VideoSourceKind::Camera(0);
    let (mut send_video, mut send_audio, mut play_audio) = (true, true, true);
    let (mut fps, mut quality, mut width) = (15u32, 60u8, 640u32);
    let mut duration = None;
    let mut save_dir: Option<PathBuf> = None;

    let mut i = 0;
    while i < args.len() {
        let flag = args[i].as_str();
        match flag {
            "--mode" => kind = Some(value(args, &mut i, flag)?.parse::<ModeKind>().map_err(bad)?),
            "--target" => target = Some(value(args, &mut i, flag)?.to_string()),
            "--local-port" => local_port = Some(num::<u16>(value(args, &mut i, flag)?, flag)?),
            "--name" => name = Some(value(args, &mut i, flag)?.to_string()),
            "--test-pattern" => source = VideoSourceKind::TestPattern,
            "--camera" => source = VideoSourceKind::Camera(num(value(args, &mut i, flag)?, flag)?),
            "--no-video" => send_video = false,
            "--no-audio" => send_audio = false,
            "--no-playback" => play_audio = false,
            "--fps" => fps = num(value(args, &mut i, flag)?, flag)?,
            "--quality" => quality = num(value(args, &mut i, flag)?, flag)?,
            "--width" => width = num(value(args, &mut i, flag)?, flag)?,
            "--duration" => duration = Some(Duration::from_secs_f64(num(value(args, &mut i, flag)?, flag)?)),
            "--save-dir" => save_dir = Some(value(args, &mut i, flag)?.into()),
            o => return Err(bad(format!("argumento desconocido {o}"))),
        }
        i += 1;
    }

    let kind = kind.ok_or_else(|| bad("falta --mode server|unicast|broadcast"))?;
    let mode = match kind {
        ModeKind::ClientToServer => Mode::ClientToServer {
            server: parse_target(target.as_deref().ok_or_else(|| bad("falta --target <ip del servidor>"))?)?,
        },
        ModeKind::Unicast => Mode::Unicast {
            peer: parse_target(target.as_deref().ok_or_else(|| bad("falta --target <ip:puerto del par>"))?)?,
        },
        ModeKind::Broadcast => {
            let t = parse_target(target.as_deref().unwrap_or("255.255.255.255"))?;
            match t {
                SocketAddr::V4(v4) => Mode::Broadcast { addr: *v4.ip(), port: v4.port() },
                _ => return Err(bad("broadcast solo existe en IPv4")),
            }
        }
    };

    let mut cfg = CallConfig::new(mode);
    if let Some(p) = local_port {
        cfg.local_port = p;
    }
    if let Some(n) = name {
        cfg.username = n;
    }
    cfg.video.source = source;
    cfg.video.fps = fps;
    cfg.video.jpeg_quality = quality;
    cfg.video.max_width = width;
    cfg.send_video = send_video;
    cfg.send_audio = send_audio;
    cfg.play_audio = play_audio;

    if let Some(d) = &save_dir {
        std::fs::create_dir_all(d)?;
    }

    let engine = CallEngine::start(cfg)?;
    let stop = install_ctrlc();
    let t0 = Instant::now();
    let mut last = engine.stats();
    let mut last_t = Instant::now();
    let mut last_save = Instant::now();

    println!("Llamada iniciada. Ctrl+C para colgar.");
    while !stop() && duration.is_none_or(|d| t0.elapsed() < d) {
        std::thread::sleep(Duration::from_millis(250));
        for l in engine.poll_logs() {
            println!("{l}");
        }
        if last_t.elapsed() >= Duration::from_secs(1) {
            let s = engine.stats();
            let dt = last_t.elapsed().as_secs_f64();
            println!(
                "[STATS] tx {:>5.0} kB/s {:>4} pkt/s ({} B/frame, {} frag) | rx {:>5.0} kB/s {:>4} pkt/s | \
                 video tx {:.1} fps rx {:.1} fps perdidos {} | audio tx {} rx {} | pares {}",
                (s.bytes_sent - last.bytes_sent) as f64 / 1024.0 / dt,
                ((s.packets_sent - last.packets_sent) as f64 / dt) as u64,
                s.last_jpeg_bytes,
                s.last_fragments,
                (s.bytes_recv - last.bytes_recv) as f64 / 1024.0 / dt,
                ((s.packets_recv - last.packets_recv) as f64 / dt) as u64,
                (s.video_frames_sent - last.video_frames_sent) as f64 / dt,
                (s.video_frames_recv - last.video_frames_recv) as f64 / dt,
                s.video_frames_dropped,
                s.audio_packets_sent - last.audio_packets_sent,
                s.audio_packets_recv - last.audio_packets_recv,
                engine.peers().len(),
            );
            last = s;
            last_t = Instant::now();
        }
        if let Some(dir) = &save_dir {
            if last_save.elapsed() >= Duration::from_secs(2) {
                last_save = Instant::now();
                for (id, f) in engine.latest_remote_frames() {
                    let path = dir.join(format!("remoto_{id:08x}.jpg"));
                    if let Some(img) = image::RgbImage::from_raw(f.width, f.height, f.rgb) {
                        let _ = img.save(&path);
                    }
                }
            }
        }
    }

    let s = engine.stats();
    engine.hangup();
    println!(
        "Llamada terminada tras {:.1} s. Enviados {} pkts / {} kB ({} frames), recibidos {} pkts / {} kB \
         ({} frames, {} perdidos), inválidos {}.",
        t0.elapsed().as_secs_f64(),
        s.packets_sent,
        s.bytes_sent / 1024,
        s.video_frames_sent,
        s.packets_recv,
        s.bytes_recv / 1024,
        s.video_frames_recv,
        s.video_frames_dropped,
        s.invalid_packets
    );
    Ok(())
}

/// Cuelga limpiamente (enviando LEAVE) con Ctrl+C o escribiendo "q" + Enter.
fn install_ctrlc() -> impl Fn() -> bool {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    let flag = Arc::new(AtomicBool::new(false));
    let f = flag.clone();
    let _ = ctrlc::set_handler(move || f.store(true, Ordering::Relaxed));
    let f = flag.clone();
    std::thread::spawn(move || {
        let mut line = String::new();
        while io::stdin().read_line(&mut line).map(|n| n > 0).unwrap_or(false) {
            if line.trim().eq_ignore_ascii_case("q") {
                f.store(true, Ordering::Relaxed);
                break;
            }
            line.clear();
        }
    });
    move || flag.load(Ordering::Relaxed)
}

fn list_cameras() -> io::Result<()> {
    #[cfg(feature = "camera")]
    {
        let cams = redes_core::media::video::list_cameras()?;
        if cams.is_empty() {
            println!("No se encontraron cámaras.");
        }
        for (i, name) in cams {
            println!("[{i}] {name}");
        }
        Ok(())
    }
    #[cfg(not(feature = "camera"))]
    Err(bad("compilado sin la feature 'camera'"))
}
