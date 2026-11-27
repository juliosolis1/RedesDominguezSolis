//! Sockets UDP y los tres modos de transmisión.

use socket2::{Domain, Protocol, Socket, Type};
use std::fmt;
use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::str::FromStr;

/// Modo de transmisión elegido en la interfaz.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// El cliente manda todo al servidor central, que lo reenvía al resto.
    ClientToServer { server: SocketAddr },
    /// Conexión directa entre dos máquinas por IP y puerto.
    Unicast { peer: SocketAddr },
    /// Difusión en la red local. `addr` suele ser 255.255.255.255 o la de la subred (x.x.x.255).
    Broadcast { addr: Ipv4Addr, port: u16 },
}

impl Mode {
    /// Dirección a la que se envían los datagramas.
    pub fn destination(&self) -> SocketAddr {
        match *self {
            Mode::ClientToServer { server } => server,
            Mode::Unicast { peer } => peer,
            Mode::Broadcast { addr, port } => SocketAddr::V4(SocketAddrV4::new(addr, port)),
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            Mode::ClientToServer { .. } => "Client-to-Server",
            Mode::Unicast { .. } => "Unicast (P2P)",
            Mode::Broadcast { .. } => "Broadcast",
        }
    }
}

impl fmt::Display for Mode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} -> {}", self.name(), self.destination())
    }
}

/// Nombre corto del modo, para parsear argumentos ("server", "unicast", "broadcast").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModeKind {
    ClientToServer,
    Unicast,
    Broadcast,
}

impl FromStr for ModeKind {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_ascii_lowercase().as_str() {
            "server" | "c2s" | "client-to-server" => Ok(Self::ClientToServer),
            "unicast" | "p2p" => Ok(Self::Unicast),
            "broadcast" | "bcast" => Ok(Self::Broadcast),
            _ => Err(format!("modo desconocido '{s}' (usa server, unicast o broadcast)")),
        }
    }
}

/// Crea un socket UDP IPv4 ya configurado para RedesCall.
///
/// * `SO_REUSEADDR` (y `SO_REUSEPORT` en Unix) para que varios clientes en la misma
///   máquina puedan escuchar el mismo puerto de broadcast.
/// * `SO_BROADCAST` si se va a difundir.
/// * Búfer de recepción grande: un frame de video son ~40 datagramas que llegan en ráfaga.
pub fn bind_udp(bind: SocketAddr, broadcast: bool, reuse: bool) -> io::Result<UdpSocket> {
    let sock = Socket::new(Domain::for_address(bind), Type::DGRAM, Some(Protocol::UDP))?;
    if reuse {
        sock.set_reuse_address(true)?;
        #[cfg(all(unix, not(any(target_os = "solaris", target_os = "illumos"))))]
        sock.set_reuse_port(true)?;
    }
    if broadcast {
        sock.set_broadcast(true)?;
    }
    let _ = sock.set_recv_buffer_size(4 * 1024 * 1024);
    let _ = sock.set_send_buffer_size(1024 * 1024);
    sock.bind(&bind.into())?;
    Ok(sock.into())
}

/// Socket del cliente según el modo.
pub fn client_socket(mode: &Mode, local_port: u16) -> io::Result<UdpSocket> {
    let any = |port| SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port));
    match *mode {
        // Puerto efímero si no se pide uno: el servidor aprende nuestra dirección del JOIN.
        Mode::ClientToServer { .. } => bind_udp(any(local_port), false, false),
        Mode::Unicast { .. } => bind_udp(any(local_port), false, false),
        // En broadcast hay que escuchar en el mismo puerto al que se difunde.
        Mode::Broadcast { port, .. } => bind_udp(any(port), true, true),
    }
}
