//! Captura y reproducción de audio. Formato en la red: PCM i16 little-endian,
//! 16 kHz, mono, bloques de 20 ms (320 muestras = 640 bytes, un solo datagrama).

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

pub const NET_SAMPLE_RATE: u32 = 16_000;
pub const CHUNK_SAMPLES: usize = 320; // 20 ms

pub fn samples_to_bytes(s: &[i16]) -> Vec<u8> {
    s.iter().flat_map(|v| v.to_le_bytes()).collect()
}

pub fn bytes_to_samples(b: &[u8]) -> Vec<i16> {
    b.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect()
}

/// Remuestreo lineal en streaming (suficiente para voz).
pub struct Resampler {
    step: f64,
    pos: f64,
    prev: f32,
}

impl Resampler {
    pub fn new(in_rate: u32, out_rate: u32) -> Self {
        Self { step: in_rate as f64 / out_rate as f64, pos: 0.0, prev: 0.0 }
    }

    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        if input.is_empty() {
            return;
        }
        // Secuencia extendida: e[0] = prev, e[i+1] = input[i]
        let n = input.len() as f64;
        let at = |i: usize| if i == 0 { self.prev } else { input[i - 1] };
        while self.pos < n {
            let i = self.pos.floor() as usize;
            let frac = (self.pos - i as f64) as f32;
            out.push(at(i) * (1.0 - frac) + at(i + 1) * frac);
            self.pos += self.step;
        }
        self.pos -= n;
        self.prev = *input.last().unwrap();
    }
}

/// Búferes de reproducción por emisor; el callback de salida los mezcla.
#[derive(Clone)]
pub struct PlaybackMixer {
    inner: Arc<Mutex<MixerState>>,
    device_rate: u32,
}

struct MixerState {
    peers: HashMap<u32, (Resampler, VecDeque<f32>)>,
    max_buffer: usize,
}

impl PlaybackMixer {
    pub fn new(device_rate: u32) -> Self {
        Self {
            inner: Arc::new(Mutex::new(MixerState {
                peers: HashMap::new(),
                // 250 ms máximo de cola: si se acumula más, se descarta lo viejo (latencia).
                max_buffer: device_rate as usize / 4,
            })),
            device_rate,
        }
    }

    pub fn push(&self, sender: u32, pcm: &[i16]) {
        let input: Vec<f32> = pcm.iter().map(|&s| s as f32 / 32768.0).collect();
        let mut st = self.inner.lock().unwrap();
        let max = st.max_buffer;
        let rate = self.device_rate;
        let (rs, q) = st
            .peers
            .entry(sender)
            .or_insert_with(|| (Resampler::new(NET_SAMPLE_RATE, rate), VecDeque::new()));
        let mut out = Vec::with_capacity(pcm.len() * 3);
        rs.process(&input, &mut out);
        q.extend(out);
        while q.len() > max {
            q.pop_front();
        }
    }

    pub fn remove(&self, sender: u32) {
        self.inner.lock().unwrap().peers.remove(&sender);
    }

    /// Llena `out` (mono) mezclando a todos los emisores.
    pub fn fill(&self, out: &mut [f32]) {
        out.iter_mut().for_each(|s| *s = 0.0);
        let mut st = self.inner.lock().unwrap();
        for (_, q) in st.peers.values_mut() {
            for s in out.iter_mut() {
                match q.pop_front() {
                    Some(v) => *s += v,
                    None => break,
                }
            }
        }
        out.iter_mut().for_each(|s| *s = s.clamp(-1.0, 1.0));
    }
}

#[cfg(feature = "audio")]
pub use device::*;

#[cfg(feature = "audio")]
mod device {
    use super::*;
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    use cpal::{SampleFormat, Stream, StreamConfig};
    use std::io;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;
    use std::thread::{self, JoinHandle};
    use std::time::Duration;

    fn err(e: impl std::fmt::Display) -> io::Error {
        io::Error::other(e.to_string())
    }

    /// Mantiene vivo un stream de cpal en un hilo propio (Stream no es Send en todas
    /// las plataformas) hasta que `stop` se pone a true.
    fn run_stream<F>(build: F, stop: Arc<AtomicBool>) -> io::Result<(JoinHandle<()>, String)>
    where
        F: FnOnce() -> io::Result<(Stream, String)> + Send + 'static,
    {
        let (tx, rx) = mpsc::channel();
        let h = thread::spawn(move || match build() {
            Ok((stream, desc)) => {
                if let Err(e) = stream.play() {
                    let _ = tx.send(Err(err(e)));
                    return;
                }
                let _ = tx.send(Ok(desc));
                while !stop.load(Ordering::Relaxed) {
                    thread::sleep(Duration::from_millis(100));
                }
                drop(stream);
            }
            Err(e) => {
                let _ = tx.send(Err(e));
            }
        });
        let desc = rx.recv().map_err(err)??;
        Ok((h, desc))
    }

    /// Abre el micrófono por defecto y llama a `on_chunk` con bloques de 20 ms a 16 kHz.
    pub fn start_capture<F>(on_chunk: F, stop: Arc<AtomicBool>) -> io::Result<(JoinHandle<()>, String)>
    where
        F: FnMut(Vec<i16>) + Send + 'static,
    {
        run_stream(
            move || {
                let host = cpal::default_host();
                let dev = host
                    .default_input_device()
                    .ok_or_else(|| err("no hay micrófono"))?;
                let supported = dev.default_input_config().map_err(err)?;
                let fmt = supported.sample_format();
                let config: StreamConfig = supported.into();
                let channels = config.channels as usize;
                let desc = format!(
                    "{} {} Hz {} canales {:?}",
                    dev.name().unwrap_or_default(),
                    config.sample_rate.0,
                    channels,
                    fmt
                );
                let mut rs = Resampler::new(config.sample_rate.0, NET_SAMPLE_RATE);
                let mut pending: Vec<i16> = Vec::with_capacity(CHUNK_SAMPLES * 2);
                let mut mono = Vec::new();
                let mut resampled = Vec::new();
                let mut on_chunk = on_chunk;
                let mut handle = move |data: &[f32]| {
                    mono.clear();
                    mono.extend(
                        data.chunks(channels)
                            .map(|f| f.iter().sum::<f32>() / channels as f32),
                    );
                    resampled.clear();
                    rs.process(&mono, &mut resampled);
                    pending.extend(
                        resampled.iter().map(|&s| (s.clamp(-1.0, 1.0) * 32767.0) as i16),
                    );
                    while pending.len() >= CHUNK_SAMPLES {
                        let chunk: Vec<i16> = pending.drain(..CHUNK_SAMPLES).collect();
                        on_chunk(chunk);
                    }
                };
                let on_err = |e| eprintln!("[AUDIO] error de captura: {e}");
                let stream = match fmt {
                    SampleFormat::F32 => {
                        dev.build_input_stream(&config, move |d: &[f32], _| handle(d), on_err, None)
                    }
                    SampleFormat::I16 => {
                        let mut tmp = Vec::new();
                        dev.build_input_stream(
                            &config,
                            move |d: &[i16], _| {
                                tmp.clear();
                                tmp.extend(d.iter().map(|&s| s as f32 / 32768.0));
                                handle(&tmp)
                            },
                            on_err,
                            None,
                        )
                    }
                    SampleFormat::U16 => {
                        let mut tmp = Vec::new();
                        dev.build_input_stream(
                            &config,
                            move |d: &[u16], _| {
                                tmp.clear();
                                tmp.extend(d.iter().map(|&s| (s as f32 - 32768.0) / 32768.0));
                                handle(&tmp)
                            },
                            on_err,
                            None,
                        )
                    }
                    other => return Err(err(format!("formato de micrófono no soportado {other:?}"))),
                }
                .map_err(err)?;
                Ok((stream, desc))
            },
            stop,
        )
    }

    struct Render {
        mono: Vec<f32>,
        mixer: PlaybackMixer,
    }

    impl Render {
        fn render(&mut self, frames: usize) -> &[f32] {
            self.mono.resize(frames, 0.0);
            self.mixer.fill(&mut self.mono);
            &self.mono
        }
    }

    /// Abre la salida por defecto y reproduce lo que haya en el mezclador.
    pub fn start_playback(
        stop: Arc<AtomicBool>,
    ) -> io::Result<(JoinHandle<()>, PlaybackMixer, String)> {
        let host = cpal::default_host();
        let dev = host
            .default_output_device()
            .ok_or_else(|| err("no hay salida de audio"))?;
        let rate = dev.default_output_config().map_err(err)?.sample_rate().0;
        let mixer = PlaybackMixer::new(rate);
        let m = mixer.clone();
        let (h, desc) = run_stream(
            move || {
                let host = cpal::default_host();
                let dev = host
                    .default_output_device()
                    .ok_or_else(|| err("no hay salida de audio"))?;
                let supported = dev.default_output_config().map_err(err)?;
                let fmt = supported.sample_format();
                let config: StreamConfig = supported.into();
                let ch = config.channels as usize;
                let desc = format!(
                    "{} {} Hz {} canales {:?}",
                    dev.name().unwrap_or_default(),
                    config.sample_rate.0,
                    ch,
                    fmt
                );
                let mut render = Render { mono: Vec::new(), mixer: m };
                let on_err = |e| eprintln!("[AUDIO] error de reproducción: {e}");
                let stream = match fmt {
                    SampleFormat::F32 => dev.build_output_stream(
                        &config,
                        move |d: &mut [f32], _| {
                            let src = render.render(d.len() / ch);
                            for (f, &s) in d.chunks_mut(ch).zip(src) {
                                f.iter_mut().for_each(|o| *o = s);
                            }
                        },
                        on_err,
                        None,
                    ),
                    SampleFormat::I16 => dev.build_output_stream(
                        &config,
                        move |d: &mut [i16], _| {
                            let src = render.render(d.len() / ch);
                            for (f, &s) in d.chunks_mut(ch).zip(src) {
                                f.iter_mut().for_each(|o| *o = (s * 32767.0) as i16);
                            }
                        },
                        on_err,
                        None,
                    ),
                    SampleFormat::U16 => dev.build_output_stream(
                        &config,
                        move |d: &mut [u16], _| {
                            let src = render.render(d.len() / ch);
                            for (f, &s) in d.chunks_mut(ch).zip(src) {
                                f.iter_mut().for_each(|o| *o = (s * 32767.0 + 32768.0) as u16);
                            }
                        },
                        on_err,
                        None,
                    ),
                    other => return Err(err(format!("formato de salida no soportado {other:?}"))),
                }
                .map_err(err)?;
                Ok((stream, desc))
            },
            stop,
        )?;
        Ok((h, mixer, desc))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resampler_length() {
        let mut rs = Resampler::new(48_000, 16_000);
        let mut out = Vec::new();
        for _ in 0..10 {
            rs.process(&[0.5; 480], &mut out);
        }
        assert!((out.len() as i64 - 1600).abs() <= 1, "{}", out.len());
        let mut rs = Resampler::new(16_000, 44_100);
        let mut out = Vec::new();
        rs.process(&[0.1; 320], &mut out);
        assert!((out.len() as i64 - 882).abs() <= 1, "{}", out.len());
    }

    #[test]
    fn pcm_bytes_roundtrip() {
        let s = [0i16, 1, -1, i16::MAX, i16::MIN];
        assert_eq!(bytes_to_samples(&samples_to_bytes(&s)), s);
    }

    #[test]
    fn mixer_sums_peers() {
        let m = PlaybackMixer::new(NET_SAMPLE_RATE);
        m.push(1, &[8192; 320]);
        m.push(2, &[8192; 320]);
        let mut out = [0f32; 100];
        m.fill(&mut out);
        assert!((out[50] - 0.5).abs() < 0.01);
    }
}
