//! `CallEngine`: une captura, red y reproducción. Es lo que usa la interfaz.
//!
//! ```no_run
//! use redes_core::{CallConfig, CallEngine, Mode};
//! let cfg = CallConfig::new(Mode::Unicast { peer: "192.168.1.20:5005".parse().unwrap() });
//! let engine = CallEngine::start(cfg).unwrap();
//! // En cada repintado de la interfaz:
//! for line in engine.poll_logs() { println!("{line}"); }
//! if let Some(f) = engine.latest_remote_frames().into_values().next() { /* pintar f.rgb */ }
//! engine.hangup();
//! ```

use crate::fragment::{fragment, Reassembler};
use crate::media::audio::{bytes_to_samples, samples_to_bytes};
use crate::media::video::{
    decode_jpeg, encode_jpeg, fit_width, VideoConfig, VideoFrame, VideoSource, VideoSourceKind,
};
use crate::protocol::{decode, encode, Header, PacketType, DEFAULT_PORT, MAX_DATAGRAM};
use crate::transport::{client_socket, Mode};
use std::collections::HashMap;
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const HEARTBEAT_EVERY: Duration = Duration::from_secs(1);
const PEER_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone)]
pub struct CallConfig {
    pub mode: Mode,
    /// Puerto local. 0 = efímero (válido en Client-to-Server). En broadcast se ignora
    /// y se usa el puerto del modo.
    pub local_port: u16,
    pub username: String,
    pub video: VideoConfig,
    pub send_video: bool,
    pub send_audio: bool,
    pub play_audio: bool,
}

impl CallConfig {
    pub fn new(mode: Mode) -> Self {
        let local_port = match mode {
            Mode::ClientToServer { .. } => 0,
            _ => DEFAULT_PORT,
        };
        Self {
            mode,
            local_port,
            username: std::env::var("USER")
                .or_else(|_| std::env::var("USERNAME"))
                .unwrap_or_else(|_| "anon".into()),
            video: VideoConfig::default(),
            send_video: true,
            send_audio: true,
            play_audio: true,
        }
    }
}

#[derive(Debug, Clone)]
pub struct PeerInfo {
    pub sender_id: u32,
    pub name: String,
    /// Dirección de origen de sus paquetes (en Client-to-Server es la del servidor).
    pub addr: SocketAddr,
    pub last_seen: Instant,
}

/// Contadores de la sesión (para la interfaz y la documentación).
#[derive(Debug, Default, Clone, Copy)]
pub struct StatsSnapshot {
    pub packets_sent: u64,
    pub bytes_sent: u64,
    pub packets_recv: u64,
    pub bytes_recv: u64,
    pub video_frames_sent: u64,
    pub video_frames_recv: u64,
    pub video_frames_dropped: u64,
    pub audio_packets_sent: u64,
    pub audio_packets_recv: u64,
    pub invalid_packets: u64,
    pub last_jpeg_bytes: u64,
    pub last_fragments: u64,
}

#[derive(Default)]
struct Stats {
    packets_sent: AtomicU64,
    bytes_sent: AtomicU64,
    packets_recv: AtomicU64,
    bytes_recv: AtomicU64,
    video_frames_sent: AtomicU64,
    video_frames_recv: AtomicU64,
    video_frames_dropped: AtomicU64,
    audio_packets_sent: AtomicU64,
    audio_packets_recv: AtomicU64,
    invalid_packets: AtomicU64,
    last_jpeg_bytes: AtomicU64,
    last_fragments: AtomicU64,
}

impl Stats {
    fn snapshot(&self) -> StatsSnapshot {
        let g = |a: &AtomicU64| a.load(Ordering::Relaxed);
        StatsSnapshot {
            packets_sent: g(&self.packets_sent),
            bytes_sent: g(&self.bytes_sent),
            packets_recv: g(&self.packets_recv),
            bytes_recv: g(&self.bytes_recv),
            video_frames_sent: g(&self.video_frames_sent),
            video_frames_recv: g(&self.video_frames_recv),
            video_frames_dropped: g(&self.video_frames_dropped),
            audio_packets_sent: g(&self.audio_packets_sent),
            audio_packets_recv: g(&self.audio_packets_recv),
            invalid_packets: g(&self.invalid_packets),
            last_jpeg_bytes: g(&self.last_jpeg_bytes),
            last_fragments: g(&self.last_fragments),
        }
    }
}

fn add(a: &AtomicU64, v: u64) {
    a.fetch_add(v, Ordering::Relaxed);
}

struct Shared {
    id: u32,
    name: String,
    mode: Mode,
    dest: SocketAddr,
    socket: UdpSocket,
    start: Instant,
    stop: Arc<AtomicBool>,
    muted: AtomicBool,
    camera_on: AtomicBool,
    stats: Stats,
    local_frame: Mutex<Option<VideoFrame>>,
    remote_frames: Mutex<HashMap<u32, VideoFrame>>,
    peers: Mutex<HashMap<u32, PeerInfo>>,
    log_tx: Mutex<Sender<String>>,
    #[cfg_attr(not(feature = "audio"), allow(dead_code))]
    audio_seq: AtomicU32,
}

impl Shared {
    fn log(&self, msg: impl Into<String>) {
        let _ = self.log_tx.lock().unwrap().send(msg.into());
    }

    fn now_ms(&self) -> u32 {
        self.start.elapsed().as_millis() as u32
    }

    fn send_raw(&self, pkt: &[u8]) -> io::Result<()> {
        self.socket.send_to(pkt, self.dest)?;
        add(&self.stats.packets_sent, 1);
        add(&self.stats.bytes_sent, pkt.len() as u64);
        Ok(())
    }

    fn send_control(&self, ptype: PacketType, payload: &[u8]) -> io::Result<()> {
        let h = Header::new(ptype, self.id, 0, self.now_ms());
        self.send_raw(&encode(&h, payload))
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }
}

/// Llamada en curso. Al soltarla (`drop`) o con `hangup()` se cierra todo.
pub struct CallEngine {
    shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
    log_rx: Receiver<String>,
}

fn random_id() -> u32 {
    let mut h = RandomState::new().build_hasher();
    h.write_u128(Instant::now().elapsed().as_nanos() ^ std::process::id() as u128);
    let v = h.finish();
    (v ^ (v >> 32)) as u32 | 1 // nunca 0
}

impl CallEngine {
    pub fn start(cfg: CallConfig) -> io::Result<Self> {
        let socket = client_socket(&cfg.mode, cfg.local_port)?;
        socket.set_read_timeout(Some(Duration::from_millis(200)))?;
        let local = socket.local_addr()?;
        let (log_tx, log_rx) = mpsc::channel();

        let shared = Arc::new(Shared {
            id: random_id(),
            name: cfg.username.clone(),
            mode: cfg.mode,
            dest: cfg.mode.destination(),
            socket,
            start: Instant::now(),
            stop: Arc::new(AtomicBool::new(false)),
            muted: AtomicBool::new(!cfg.send_audio),
            camera_on: AtomicBool::new(cfg.send_video),
            stats: Stats::default(),
            local_frame: Mutex::new(None),
            remote_frames: Mutex::new(HashMap::new()),
            peers: Mutex::new(HashMap::new()),
            log_tx: Mutex::new(log_tx),
            audio_seq: AtomicU32::new(0),
        });
        shared.log(format!(
            "[NET] Socket UDP en {local}. Modo {} (id {:08x}, usuario '{}').",
            cfg.mode, shared.id, shared.name
        ));

        let mut threads = Vec::new();

        // Audio: reproducción primero, porque el receptor le entrega muestras.
        #[allow(unused_mut)]
        let mut mixer: Option<crate::media::audio::PlaybackMixer> = None;
        #[cfg(feature = "audio")]
        {
            if cfg.play_audio {
                match crate::media::audio::start_playback(shared.stop.clone()) {
                    Ok((h, m, desc)) => {
                        shared.log(format!("[AUDIO] Salida: {desc}"));
                        threads.push(h);
                        mixer = Some(m);
                    }
                    Err(e) => shared.log(format!("[AUDIO] Sin salida de audio: {e}")),
                }
            }
            let s = shared.clone();
            match crate::media::audio::start_capture(
                move |chunk| send_audio(&s, &chunk),
                shared.stop.clone(),
            ) {
                Ok((h, desc)) => {
                    shared.log(format!("[AUDIO] Micrófono: {desc}"));
                    threads.push(h);
                }
                Err(e) => shared.log(format!("[AUDIO] Sin micrófono: {e}")),
            }
        }
        #[cfg(not(feature = "audio"))]
        shared.log("[AUDIO] Compilado sin audio.");

        let (dec_tx, dec_rx) = mpsc::sync_channel::<(u32, u32, Vec<u8>)>(4);
        threads.push(spawn("rx", shared.clone(), move |s| receive_loop(s, dec_tx, mixer)));
        threads.push(spawn("decode", shared.clone(), move |s| decode_loop(s, dec_rx)));
        threads.push(spawn("heartbeat", shared.clone(), heartbeat_loop));
        let video = cfg.video;
        threads.push(spawn("video", shared.clone(), move |s| video_loop(s, video)));

        Ok(Self { shared, threads, log_rx })
    }

    pub fn id(&self) -> u32 {
        self.shared.id
    }

    pub fn mode(&self) -> Mode {
        self.shared.mode
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.shared.socket.local_addr()
    }

    /// Líneas nuevas para la consola de la interfaz.
    pub fn poll_logs(&self) -> Vec<String> {
        self.log_rx.try_iter().collect()
    }

    pub fn latest_local_frame(&self) -> Option<VideoFrame> {
        self.shared.local_frame.lock().unwrap().clone()
    }

    /// Último frame de cada participante remoto, por `sender_id`.
    pub fn latest_remote_frames(&self) -> HashMap<u32, VideoFrame> {
        self.shared.remote_frames.lock().unwrap().clone()
    }

    pub fn peers(&self) -> Vec<PeerInfo> {
        self.shared.peers.lock().unwrap().values().cloned().collect()
    }

    pub fn stats(&self) -> StatsSnapshot {
        self.shared.stats.snapshot()
    }

    pub fn set_muted(&self, muted: bool) {
        self.shared.muted.store(muted, Ordering::Relaxed);
        self.shared.log(if muted { "[AUDIO] Micrófono silenciado." } else { "[AUDIO] Micrófono activo." });
    }

    pub fn is_muted(&self) -> bool {
        self.shared.muted.load(Ordering::Relaxed)
    }

    pub fn set_camera_enabled(&self, on: bool) {
        self.shared.camera_on.store(on, Ordering::Relaxed);
        if !on {
            *self.shared.local_frame.lock().unwrap() = None;
        }
        self.shared.log(if on { "[VIDEO] Cámara encendida." } else { "[VIDEO] Cámara apagada." });
    }

    pub fn is_camera_enabled(&self) -> bool {
        self.shared.camera_on.load(Ordering::Relaxed)
    }

    /// Cuelga: avisa a los demás (LEAVE), detiene hilos y cierra el socket.
    pub fn hangup(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        if self.shared.stopped() {
            return;
        }
        // Primero se paran los hilos para que no salga media después del LEAVE.
        self.shared.stop.store(true, Ordering::Relaxed);
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
        let _ = self.shared.send_control(PacketType::Leave, &[]);
    }
}

impl Drop for CallEngine {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn spawn<F>(name: &str, s: Arc<Shared>, f: F) -> JoinHandle<()>
where
    F: FnOnce(Arc<Shared>) + Send + 'static,
{
    thread::Builder::new()
        .name(format!("redes-{name}"))
        .spawn(move || f(s))
        .expect("no se pudo crear hilo")
}

#[cfg_attr(not(feature = "audio"), allow(dead_code))]
fn send_audio(s: &Shared, chunk: &[i16]) {
    if s.stopped() || s.muted.load(Ordering::Relaxed) {
        return;
    }
    let seq = s.audio_seq.fetch_add(1, Ordering::Relaxed);
    let h = Header::new(PacketType::Audio, s.id, seq, s.now_ms());
    if s.send_raw(&encode(&h, &samples_to_bytes(chunk))).is_ok() {
        add(&s.stats.audio_packets_sent, 1);
    }
}

fn video_loop(s: Arc<Shared>, cfg: VideoConfig) {
    let mut source = match VideoSource::open(cfg.source) {
        Ok(src) => src,
        Err(e) => {
            s.log(format!("[VIDEO] No se pudo abrir {:?}: {e}. Uso patrón de prueba.", cfg.source));
            VideoSource::open(VideoSourceKind::TestPattern).expect("patrón de prueba")
        }
    };
    s.log(format!("[VIDEO] Fuente: {}", source.description()));
    let interval = Duration::from_secs_f64(1.0 / cfg.fps.max(1) as f64);
    let mut next = Instant::now();
    let mut seq: u32 = 0;
    let mut errors = 0u32;

    while !s.stopped() {
        if !s.camera_on.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(100));
            continue;
        }
        // La cámara entrega a su ritmo (p. ej. 30 fps); se envía solo a `cfg.fps`.
        let img = match source.capture() {
            Ok(i) => i,
            Err(e) => {
                errors += 1;
                if errors % 30 == 1 {
                    s.log(format!("[VIDEO] Error de captura: {e}"));
                }
                thread::sleep(Duration::from_millis(50));
                continue;
            }
        };
        let now = Instant::now();
        if now < next {
            if matches!(source, VideoSource::TestPattern { .. }) {
                thread::sleep(next - now);
            } else {
                continue;
            }
        }
        next = (next + interval).max(Instant::now());

        let img = fit_width(img, cfg.max_width);
        let jpeg = match encode_jpeg(&img, cfg.jpeg_quality) {
            Ok(j) => j,
            Err(e) => {
                s.log(format!("[VIDEO] Error JPEG: {e}"));
                continue;
            }
        };
        *s.local_frame.lock().unwrap() = Some(VideoFrame::from_image(img, seq));

        let pkts = fragment(PacketType::Video, s.id, seq, s.now_ms(), &jpeg);
        add(&s.stats.video_frames_sent, 1);
        s.stats.last_jpeg_bytes.store(jpeg.len() as u64, Ordering::Relaxed);
        s.stats.last_fragments.store(pkts.len() as u64, Ordering::Relaxed);
        for p in &pkts {
            if let Err(e) = s.send_raw(p) {
                s.log(format!("[NET] Error enviando video: {e}"));
                break;
            }
        }
        seq = seq.wrapping_add(1);
    }
}

fn receive_loop(
    s: Arc<Shared>,
    dec_tx: SyncSender<(u32, u32, Vec<u8>)>,
    mixer: Option<crate::media::audio::PlaybackMixer>,
) {
    let mut buf = vec![0u8; MAX_DATAGRAM + 64];
    let mut reasm = Reassembler::default();
    let mut server_acked = false;

    while !s.stopped() {
        let (n, from) = match s.socket.recv_from(&mut buf) {
            Ok(x) => x,
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => continue,
            // En Windows, un ICMP "puerto inalcanzable" aparece como ConnectionReset en UDP.
            Err(e) if e.kind() == io::ErrorKind::ConnectionReset => continue,
            Err(e) => {
                s.log(format!("[NET] Error de recepción: {e}"));
                thread::sleep(Duration::from_millis(100));
                continue;
            }
        };
        let (h, payload) = match decode(&buf[..n]) {
            Ok(x) => x,
            Err(_) => {
                add(&s.stats.invalid_packets, 1);
                continue;
            }
        };
        if h.sender_id == s.id {
            continue; // nuestro propio broadcast
        }
        add(&s.stats.packets_recv, 1);
        add(&s.stats.bytes_recv, n as u64);

        match h.ptype {
            PacketType::JoinAck | PacketType::Leave => {}
            PacketType::Join | PacketType::Heartbeat => {
                let name = String::from_utf8_lossy(payload).into_owned();
                touch_peer(&s, h.sender_id, from, Some(name));
            }
            PacketType::Video | PacketType::Audio => touch_peer(&s, h.sender_id, from, None),
        }

        match h.ptype {
            PacketType::Video => {
                if let Some(frame) = reasm.push(&h, payload) {
                    match dec_tx.try_send((frame.sender_id, frame.seq, frame.data)) {
                        Ok(()) | Err(TrySendError::Full(_)) => {}
                        Err(TrySendError::Disconnected(_)) => break,
                    }
                }
                s.stats.video_frames_dropped.store(reasm.dropped_frames, Ordering::Relaxed);
            }
            PacketType::Audio => {
                add(&s.stats.audio_packets_recv, 1);
                if let Some(m) = &mixer {
                    m.push(h.sender_id, &bytes_to_samples(payload));
                }
            }
            PacketType::Join | PacketType::Heartbeat => {}
            PacketType::JoinAck => {
                if !server_acked {
                    server_acked = true;
                    let peers = if payload.len() >= 2 { u16::from_be_bytes([payload[0], payload[1]]) } else { 0 };
                    s.log(format!("[NET] Servidor {from} confirmó la conexión ({peers} clientes en la sala)."));
                }
            }
            PacketType::Leave => {
                reasm.forget(h.sender_id);
                if let Some(m) = &mixer {
                    m.remove(h.sender_id);
                }
                remove_peer(&s, h.sender_id, "colgó");
            }
        }
    }
}

fn touch_peer(s: &Shared, id: u32, addr: SocketAddr, name: Option<String>) {
    let mut peers = s.peers.lock().unwrap();
    match peers.get_mut(&id) {
        Some(p) => {
            p.last_seen = Instant::now();
            p.addr = addr;
            if let Some(n) = name {
                if p.name != n && !n.is_empty() {
                    s.log(format!("[NET] Participante {id:08x} se identificó como '{n}'"));
                    p.name = n;
                }
            }
        }
        None => {
            let name = name.unwrap_or_else(|| format!("{id:08x}"));
            s.log(format!("[NET] Participante conectado: '{name}' (id {id:08x}) vía {addr}"));
            peers.insert(id, PeerInfo { sender_id: id, name, addr, last_seen: Instant::now() });
        }
    }
}

fn remove_peer(s: &Shared, id: u32, why: &str) {
    if let Some(p) = s.peers.lock().unwrap().remove(&id) {
        s.log(format!("[NET] Participante '{}' {why}.", p.name));
    }
    s.remote_frames.lock().unwrap().remove(&id);
}

fn decode_loop(s: Arc<Shared>, rx: Receiver<(u32, u32, Vec<u8>)>) {
    while !s.stopped() {
        let (sender, seq, jpeg) = match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(x) => x,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        match decode_jpeg(&jpeg) {
            Ok(img) => {
                add(&s.stats.video_frames_recv, 1);
                s.remote_frames.lock().unwrap().insert(sender, VideoFrame::from_image(img, seq));
            }
            Err(_) => add(&s.stats.invalid_packets, 1),
        }
    }
}

fn heartbeat_loop(s: Arc<Shared>) {
    let name = s.name.as_bytes().to_vec();
    if let Err(e) = s.send_control(PacketType::Join, &name) {
        s.log(format!("[NET] No se pudo enviar JOIN a {}: {e}", s.dest));
    }
    while !s.stopped() {
        thread::sleep(HEARTBEAT_EVERY);
        let _ = s.send_control(PacketType::Heartbeat, &name);
        let stale: Vec<u32> = s
            .peers
            .lock()
            .unwrap()
            .values()
            .filter(|p| p.last_seen.elapsed() > PEER_TIMEOUT)
            .map(|p| p.sender_id)
            .collect();
        for id in stale {
            remove_peer(&s, id, "dejó de responder (timeout)");
        }
    }
}
