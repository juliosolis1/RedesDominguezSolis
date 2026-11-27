//! Backend de red de RedesCall.
//!
//! * [`protocol`]: cabecera de 20 bytes y tipos de paquete.
//! * [`fragment`]: partir frames en datagramas <= MTU y reensamblarlos.
//! * [`transport`]: sockets UDP y modos Client-to-Server / Unicast / Broadcast.
//! * [`media`]: cámara (nokhwa), JPEG, micrófono y altavoz (cpal).
//! * [`engine`]: [`CallEngine`], la API que consume la interfaz.

pub mod engine;
pub mod fragment;
pub mod media;
pub mod protocol;
pub mod transport;

pub use engine::{CallConfig, CallEngine, PeerInfo, StatsSnapshot};
pub use media::video::{VideoConfig, VideoFrame, VideoSourceKind};
pub use transport::{Mode, ModeKind};
