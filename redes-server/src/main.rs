//! Servidor central de RedesCall (modo Client-to-Server).
//!
//! Recibe los datagramas de cada cliente y los reenvía tal cual a todos los demás.
//! No decodifica video ni audio: solo mira la cabecera para saber quién es quién.
//!
//! Uso: `redes-server [--bind 0.0.0.0] [--port 5005] [--verbose]`

use redes_core::protocol::{decode, encode, Header, PacketType, DEFAULT_PORT, MAX_DATAGRAM};
use redes_core::transport::bind_udp;
use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

const PEER_TIMEOUT: Duration = Duration::from_secs(5);
const REPORT_EVERY: Duration = Duration::from_secs(10);

struct Client {
    id: u32,
    name: String,
    last_seen: Instant,
    pkts_in: u64,
    bytes_in: u64,
}

#[derive(Default)]
struct Counters {
    pkts_in: u64,
    pkts_out: u64,
    bytes_in: u64,
    bytes_out: u64,
    invalid: u64,
}

struct Server {
    sock: UdpSocket,
    clients: HashMap<SocketAddr, Client>,
    c: Counters,
    start: Instant,
    verbose: bool,
}

fn ts() -> String {
    let s = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    format!("{:02}:{:02}:{:02}", (s / 3600) % 24, (s / 60) % 60, s % 60)
}

macro_rules! log {
    ($($t:tt)*) => { println!("[{} UTC] {}", ts(), format!($($t)*)) };
}

impl Server {
    fn handle(&mut self, buf: &[u8], from: SocketAddr) {
        let (h, payload) = match decode(buf) {
            Ok(x) => x,
            Err(e) => {
                self.c.invalid += 1;
                if self.verbose {
                    log!("Paquete inválido de {from}: {e}");
                }
                return;
            }
        };
        self.c.pkts_in += 1;
        self.c.bytes_in += buf.len() as u64;

        match h.ptype {
            PacketType::Join | PacketType::Heartbeat => {
                let name = String::from_utf8_lossy(payload).into_owned();
                let is_new = !self.clients.contains_key(&from);
                let c = self.clients.entry(from).or_insert_with(|| Client {
                    id: h.sender_id,
                    name: name.clone(),
                    last_seen: Instant::now(),
                    pkts_in: 0,
                    bytes_in: 0,
                });
                c.last_seen = Instant::now();
                c.id = h.sender_id;
                c.name = name.clone();
                if is_new {
                    log!(
                        "JOIN  '{name}' id={:08x} desde {from}. Clientes: {}",
                        h.sender_id,
                        self.clients.len()
                    );
                }
                if h.ptype == PacketType::Join || is_new {
                    self.ack(from);
                }
                // Los demás también deben saber que está (para sus listas de participantes).
                self.forward(buf, from);
            }
            PacketType::Leave => {
                if let Some(c) = self.clients.remove(&from) {
                    log!("LEAVE '{}' ({from}). Clientes: {}", c.name, self.clients.len());
                }
                self.forward(buf, from);
            }
            PacketType::Video | PacketType::Audio => {
                match self.clients.get_mut(&from) {
                    Some(c) => {
                        c.last_seen = Instant::now();
                        c.pkts_in += 1;
                        c.bytes_in += buf.len() as u64;
                    }
                    None => {
                        // Cliente que no hizo JOIN (o el servidor se reinició): lo registramos.
                        log!("Media de {from} sin JOIN previo; registrando id={:08x}", h.sender_id);
                        self.clients.insert(
                            from,
                            Client {
                                id: h.sender_id,
                                name: format!("{:08x}", h.sender_id),
                                last_seen: Instant::now(),
                                pkts_in: 1,
                                bytes_in: buf.len() as u64,
                            },
                        );
                        self.ack(from);
                    }
                }
                self.forward(buf, from);
            }
            PacketType::JoinAck => {} // solo lo emite el servidor
        }
    }

    fn ack(&mut self, to: SocketAddr) {
        let n = self.clients.len() as u16;
        let h = Header::new(PacketType::JoinAck, 0, 0, self.start.elapsed().as_millis() as u32);
        let pkt = encode(&h, &n.to_be_bytes());
        self.send(&pkt, to);
    }

    /// Reenvía el datagrama sin modificarlo a todos menos al emisor.
    fn forward(&mut self, pkt: &[u8], from: SocketAddr) {
        let targets: Vec<SocketAddr> = self.clients.keys().filter(|a| **a != from).copied().collect();
        for to in targets {
            self.send(pkt, to);
        }
    }

    fn send(&mut self, pkt: &[u8], to: SocketAddr) {
        match self.sock.send_to(pkt, to) {
            Ok(n) => {
                self.c.pkts_out += 1;
                self.c.bytes_out += n as u64;
            }
            Err(e) if self.verbose => log!("Error enviando a {to}: {e}"),
            Err(_) => {}
        }
    }

    fn expire(&mut self) {
        let gone: Vec<SocketAddr> = self
            .clients
            .iter()
            .filter(|(_, c)| c.last_seen.elapsed() > PEER_TIMEOUT)
            .map(|(a, _)| *a)
            .collect();
        for a in gone {
            let c = self.clients.remove(&a).unwrap();
            log!("TIMEOUT '{}' id={:08x} ({a}). Clientes: {}", c.name, c.id, self.clients.len());
            // Avisamos al resto como si hubiera colgado.
            let h = Header::new(PacketType::Leave, c.id, 0, self.start.elapsed().as_millis() as u32);
            self.forward(&encode(&h, &[]), a);
        }
    }

    fn report(&self, since: Duration) {
        let secs = since.as_secs_f64().max(0.001);
        log!(
            "Estado: {} clientes | in {} pkts ({:.1} kB/s) | out {} pkts ({:.1} kB/s) | inválidos {}",
            self.clients.len(),
            self.c.pkts_in,
            self.c.bytes_in as f64 / 1024.0 / secs,
            self.c.pkts_out,
            self.c.bytes_out as f64 / 1024.0 / secs,
            self.c.invalid
        );
        for (a, c) in &self.clients {
            log!("   - '{}' {a} id={:08x}: {} pkts, {} kB", c.name, c.id, c.pkts_in, c.bytes_in / 1024);
        }
    }
}

fn main() -> io::Result<()> {
    let mut bind_ip: IpAddr = Ipv4Addr::UNSPECIFIED.into();
    let mut port = DEFAULT_PORT;
    let mut verbose = false;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--port" | "-p" => port = args.next().and_then(|v| v.parse().ok()).expect("--port <número>"),
            "--bind" | "-b" => bind_ip = args.next().and_then(|v| v.parse().ok()).expect("--bind <ip>"),
            "--verbose" | "-v" => verbose = true,
            "--help" | "-h" => {
                println!("redes-server [--bind 0.0.0.0] [--port {DEFAULT_PORT}] [--verbose]");
                return Ok(());
            }
            other => {
                eprintln!("Argumento desconocido: {other}");
                std::process::exit(2);
            }
        }
    }

    let addr = SocketAddr::new(bind_ip, port);
    let sock = bind_udp(addr, false, false)?;
    sock.set_read_timeout(Some(Duration::from_millis(500)))?;
    log!("Servidor RedesCall escuchando UDP en {addr}");

    let mut srv = Server { sock, clients: HashMap::new(), c: Counters::default(), start: Instant::now(), verbose };
    let mut buf = vec![0u8; MAX_DATAGRAM + 64];
    let mut last_report = Instant::now();
    let mut last_expire = Instant::now();

    loop {
        match srv.sock.recv_from(&mut buf) {
            Ok((n, from)) => srv.handle(&buf[..n], from),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::ConnectionReset
                ) => {}
            Err(e) => log!("Error de recepción: {e}"),
        }
        if last_expire.elapsed() > Duration::from_millis(500) {
            srv.expire();
            last_expire = Instant::now();
        }
        if last_report.elapsed() > REPORT_EVERY {
            if !srv.clients.is_empty() {
                srv.report(srv.start.elapsed());
            }
            last_report = Instant::now();
        }
    }
}
