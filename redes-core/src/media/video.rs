//! Captura de video (cámara o patrón de prueba) y compresión JPEG.

use image::{codecs::jpeg::JpegEncoder, imageops::FilterType, ImageFormat, RgbImage};
use std::io;
use std::time::Instant;

/// De dónde salen los frames locales.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoSourceKind {
    /// Cámara web por índice (0 = la primera).
    Camera(u32),
    /// Imagen sintética animada. Sirve en VMs sin cámara y para pruebas de estrés.
    TestPattern,
}

#[derive(Debug, Clone, Copy)]
pub struct VideoConfig {
    pub source: VideoSourceKind,
    /// Ancho máximo enviado; la imagen se escala manteniendo proporción.
    pub max_width: u32,
    pub fps: u32,
    /// Calidad JPEG 1-100.
    pub jpeg_quality: u8,
}

impl Default for VideoConfig {
    fn default() -> Self {
        Self { source: VideoSourceKind::Camera(0), max_width: 640, fps: 15, jpeg_quality: 60 }
    }
}

/// Frame RGB8 listo para pintar (egui: `ColorImage::from_rgb([w, h], &rgb)`).
#[derive(Clone)]
pub struct VideoFrame {
    pub width: u32,
    pub height: u32,
    pub rgb: Vec<u8>,
    /// Id de frame (seq del protocolo) o contador local.
    pub seq: u32,
    pub at: Instant,
}

impl VideoFrame {
    pub fn from_image(img: RgbImage, seq: u32) -> Self {
        let (width, height) = img.dimensions();
        Self { width, height, rgb: img.into_raw(), seq, at: Instant::now() }
    }
}

pub enum VideoSource {
    #[cfg(feature = "camera")]
    Camera(Box<nokhwa::Camera>),
    TestPattern { start: Instant, n: u32 },
}

impl VideoSource {
    pub fn open(kind: VideoSourceKind) -> io::Result<Self> {
        match kind {
            VideoSourceKind::TestPattern => Ok(Self::TestPattern { start: Instant::now(), n: 0 }),
            #[cfg(feature = "camera")]
            VideoSourceKind::Camera(index) => open_camera(index).map(|c| Self::Camera(Box::new(c))),
            #[cfg(not(feature = "camera"))]
            VideoSourceKind::Camera(_) => Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "compilado sin la feature 'camera'",
            )),
        }
    }

    pub fn description(&self) -> String {
        match self {
            #[cfg(feature = "camera")]
            Self::Camera(c) => {
                let f = c.camera_format();
                format!(
                    "{} {}x{} {:?} @{} fps",
                    c.info().human_name(),
                    f.resolution().width(),
                    f.resolution().height(),
                    f.format(),
                    f.frame_rate()
                )
            }
            Self::TestPattern { .. } => "patrón de prueba 640x480".into(),
        }
    }

    /// Bloquea hasta tener el siguiente frame.
    pub fn capture(&mut self) -> io::Result<RgbImage> {
        match self {
            #[cfg(feature = "camera")]
            Self::Camera(cam) => {
                let buf = cam.frame().map_err(io::Error::other)?;
                buf.decode_image::<nokhwa::pixel_format::RgbFormat>()
                    .map_err(io::Error::other)
            }
            Self::TestPattern { start, n } => {
                *n += 1;
                Ok(test_pattern(640, 480, start.elapsed().as_secs_f32(), *n))
            }
        }
    }
}

#[cfg(feature = "camera")]
fn open_camera(index: u32) -> io::Result<nokhwa::Camera> {
    use nokhwa::pixel_format::RgbFormat;
    use nokhwa::utils::{
        CameraFormat, CameraIndex, FrameFormat, RequestedFormat, RequestedFormatType, Resolution,
    };
    let idx = CameraIndex::Index(index);
    // Pedimos 640x480 MJPEG: menos CPU que decodificar 1080p y escalar.
    let wanted = CameraFormat::new(Resolution::new(640, 480), FrameFormat::MJPEG, 30);
    let mut cam = nokhwa::Camera::new(
        idx.clone(),
        RequestedFormat::new::<RgbFormat>(RequestedFormatType::Closest(wanted)),
    )
    .or_else(|_| {
        nokhwa::Camera::new(
            idx,
            RequestedFormat::new::<RgbFormat>(RequestedFormatType::AbsoluteHighestFrameRate),
        )
    })
    .map_err(io::Error::other)?;
    cam.open_stream().map_err(io::Error::other)?;
    Ok(cam)
}

/// Cámaras disponibles: (índice, nombre).
#[cfg(feature = "camera")]
pub fn list_cameras() -> io::Result<Vec<(String, String)>> {
    let cams = nokhwa::query(nokhwa::utils::ApiBackend::Auto).map_err(io::Error::other)?;
    Ok(cams
        .into_iter()
        .map(|c| (c.index().to_string(), format!("{} ({})", c.human_name(), c.description())))
        .collect())
}

/// Barras de color con una franja que se mueve y un contador, para ver que el video fluye.
pub fn test_pattern(w: u32, h: u32, t: f32, n: u32) -> RgbImage {
    const BARS: [[u8; 3]; 7] = [
        [235, 235, 235],
        [235, 235, 16],
        [16, 235, 235],
        [16, 235, 16],
        [235, 16, 235],
        [235, 16, 16],
        [16, 16, 235],
    ];
    let band_x = ((t * 160.0) as u32) % w;
    let mut img = RgbImage::from_fn(w, h, |x, y| {
        if x.abs_diff(band_x) < 12 {
            return image::Rgb([0, 0, 0]);
        }
        if y > h * 3 / 4 {
            // Degradado inferior para que la compresión tenga algo de detalle.
            let v = ((x * 255) / w) as u8;
            return image::Rgb([v, v, v]);
        }
        image::Rgb(BARS[(x * 7 / w) as usize])
    });
    // Contador binario de frames (16 cuadritos) en la esquina superior izquierda.
    for bit in 0..16u32 {
        let on = (n >> (15 - bit)) & 1 == 1;
        let c = if on { [0, 0, 0] } else { [255, 255, 255] };
        for dy in 0..14 {
            for dx in 0..14 {
                img.put_pixel(8 + bit * 16 + dx, 8 + dy, image::Rgb(c));
            }
        }
    }
    img
}

/// Escala la imagen si es más ancha que `max_width`.
pub fn fit_width(img: RgbImage, max_width: u32) -> RgbImage {
    if img.width() <= max_width {
        return img;
    }
    let h = (img.height() as u64 * max_width as u64 / img.width() as u64).max(1) as u32;
    image::imageops::resize(&img, max_width, h, FilterType::Triangle)
}

pub fn encode_jpeg(img: &RgbImage, quality: u8) -> io::Result<Vec<u8>> {
    let mut out = Vec::with_capacity(48 * 1024);
    JpegEncoder::new_with_quality(&mut out, quality.clamp(1, 100))
        .encode_image(img)
        .map_err(io::Error::other)?;
    Ok(out)
}

pub fn decode_jpeg(data: &[u8]) -> io::Result<RgbImage> {
    image::load_from_memory_with_format(data, ImageFormat::Jpeg)
        .map(|i| i.to_rgb8())
        .map_err(io::Error::other)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jpeg_roundtrip_fits_a_few_datagrams() {
        let img = test_pattern(640, 480, 0.5, 3);
        let jpg = encode_jpeg(&img, 60).unwrap();
        assert!(jpg.len() < 100_000, "jpeg de {} bytes", jpg.len());
        let back = decode_jpeg(&jpg).unwrap();
        assert_eq!(back.dimensions(), (640, 480));
    }

    #[test]
    fn fit_width_keeps_aspect() {
        let img = RgbImage::new(1920, 1080);
        assert_eq!(fit_width(img, 640).dimensions(), (640, 360));
    }
}
