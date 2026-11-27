use eframe::egui;
use redes_core::{CallConfig, CallEngine, Mode, VideoFrame};
use std::net::{Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant};

/// Máximo de líneas en la consola de logs (evita que crezca sin límite).
const MAX_LOG_LINES: usize = 500;

/// Textura de egui más el id del frame que contiene, para no re-subirla si no cambió.
struct VideoTexture {
    handle: egui::TextureHandle,
    sender: u32,
    seq: u32,
}

pub struct RedesApp {
    engine: Option<CallEngine>,
    port_input: String,
    local_port_input: String,
    target_ip: String,
    username: String,
    selected_mode: usize,
    log_output: String,
    is_muted: bool,
    is_cam_off: bool,
    remote_tex: Option<VideoTexture>,
    local_tex: Option<VideoTexture>,
    stats_line: String,
    last_stats: (Instant, u64, u64),
}

impl Default for RedesApp {
    fn default() -> Self {
        Self {
            engine: None,
            port_input: "5005".to_string(),
            local_port_input: "5005".to_string(),
            target_ip: "127.0.0.1".to_string(),
            username: std::env::var("USER")
                .or_else(|_| std::env::var("USERNAME"))
                .unwrap_or_else(|_| "anon".into()),
            selected_mode: 0,
            log_output: "[INIT] Interfaz nativa Rust iniciada.\n[NET] Sin conexión establecida (Socket Inactivo).".to_string(),
            is_muted: false,
            is_cam_off: false,
            remote_tex: None,
            local_tex: None,
            stats_line: String::new(),
            last_stats: (Instant::now(), 0, 0),
        }
    }
}

impl RedesApp {
    fn log(&mut self, line: &str) {
        self.log_output.push('\n');
        self.log_output.push_str(line);
        let lines = self.log_output.lines().count();
        if lines > MAX_LOG_LINES {
            let cut = self
                .log_output
                .match_indices('\n')
                .nth(lines - MAX_LOG_LINES - 1)
                .map(|(i, _)| i + 1)
                .unwrap_or(0);
            self.log_output.drain(..cut);
        }
    }

    /// Construye el modo a partir de los campos del panel.
    fn build_mode(&self) -> Result<(Mode, u16), String> {
        let port: u16 = self
            .port_input
            .trim()
            .parse()
            .map_err(|_| "El puerto debe ser numérico (1-65535).".to_string())?;
        let ip: Ipv4Addr = self
            .target_ip
            .trim()
            .parse()
            .map_err(|_| format!("IP inválida: '{}'", self.target_ip.trim()))?;
        let local_port: u16 = self
            .local_port_input
            .trim()
            .parse()
            .map_err(|_| "El puerto local debe ser numérico.".to_string())?;
        Ok(match self.selected_mode {
            0 => (Mode::ClientToServer { server: SocketAddr::from((ip, port)) }, 0),
            1 => (Mode::Unicast { peer: SocketAddr::from((ip, port)) }, local_port),
            _ => (Mode::Broadcast { addr: ip, port }, port),
        })
    }

    fn start_call(&mut self) {
        if self.engine.is_some() {
            self.log("[NET] Ya hay una llamada en curso. Cuelga primero.");
            return;
        }
        let (mode, local_port) = match self.build_mode() {
            Ok(m) => m,
            Err(e) => {
                self.log(&format!("[ERROR] {e}"));
                return;
            }
        };
        if let Mode::Broadcast { addr, .. } = mode {
            if addr.is_loopback() && addr != Ipv4Addr::new(127, 255, 255, 255) {
                self.log("[AVISO] En broadcast la IP debe ser de difusión: 255.255.255.255 o x.x.x.255 de tu subred.");
            }
        }
        let mut cfg = CallConfig::new(mode);
        cfg.local_port = local_port;
        cfg.username = self.username.trim().to_string();
        cfg.send_audio = !self.is_muted;
        cfg.send_video = !self.is_cam_off;
        match CallEngine::start(cfg) {
            Ok(engine) => {
                self.engine = Some(engine);
                self.last_stats = (Instant::now(), 0, 0);
            }
            Err(e) => self.log(&format!("[ERROR] No se pudo iniciar la transmisión: {e}")),
        }
    }

    fn hang_up(&mut self) {
        if let Some(engine) = self.engine.take() {
            let s = engine.stats();
            engine.hangup();
            self.log(&format!(
                "[NET] Llamada finalizada. Enviados {} paquetes ({} kB), recibidos {} ({} kB), frames perdidos {}. Socket cerrado.",
                s.packets_sent,
                s.bytes_sent / 1024,
                s.packets_recv,
                s.bytes_recv / 1024,
                s.video_frames_dropped
            ));
        } else {
            self.log("[NET] No hay llamada activa.");
        }
        self.remote_tex = None;
        self.local_tex = None;
        self.stats_line.clear();
    }

    /// Lee logs, frames y estadísticas del motor. Se llama en cada repintado.
    fn poll_engine(&mut self, ctx: &egui::Context) {
        let Some(engine) = &self.engine else { return };
        let logs = engine.poll_logs();

        // Video remoto: el primer participante (orden estable por id).
        let mut remotes: Vec<(u32, VideoFrame)> = engine.latest_remote_frames().into_iter().collect();
        remotes.sort_by_key(|(id, _)| *id);
        let remote = remotes.into_iter().next();
        let local = engine.latest_local_frame();

        let now = Instant::now();
        let stats = engine.stats();
        let peers = engine.peers();

        update_texture(ctx, &mut self.remote_tex, "video_remoto", remote);
        update_texture(ctx, &mut self.local_tex, "video_local", local.map(|f| (0, f)));

        let (t0, tx0, rx0) = self.last_stats;
        let dt = now.duration_since(t0).as_secs_f64();
        if dt >= 1.0 {
            self.stats_line = format!(
                "TX {:.0} kB/s | RX {:.0} kB/s | {} frag/frame | perdidos {} | participantes: {}",
                (stats.bytes_sent - tx0) as f64 / 1024.0 / dt,
                (stats.bytes_recv - rx0) as f64 / 1024.0 / dt,
                stats.last_fragments,
                stats.video_frames_dropped,
                if peers.is_empty() {
                    "ninguno".to_string()
                } else {
                    peers.iter().map(|p| p.name.as_str()).collect::<Vec<_>>().join(", ")
                }
            );
            self.last_stats = (now, stats.bytes_sent, stats.bytes_recv);
        }

        for l in logs {
            self.log(&l);
        }
        // Mientras haya llamada, repintar a ~30 fps para que el video avance.
        ctx.request_repaint_after(Duration::from_millis(33));
    }
}

fn update_texture(
    ctx: &egui::Context,
    slot: &mut Option<VideoTexture>,
    name: &str,
    frame: Option<(u32, VideoFrame)>,
) {
    let Some((sender, f)) = frame else {
        *slot = None;
        return;
    };
    if let Some(t) = slot {
        if t.sender == sender && t.seq == f.seq {
            return; // mismo frame, no re-subir a la GPU
        }
    }
    let img = egui::ColorImage::from_rgb([f.width as usize, f.height as usize], &f.rgb);
    match slot {
        Some(t) => {
            t.handle.set(img, egui::TextureOptions::LINEAR);
            t.sender = sender;
            t.seq = f.seq;
        }
        None => {
            *slot = Some(VideoTexture {
                handle: ctx.load_texture(name, img, egui::TextureOptions::LINEAR),
                sender,
                seq: f.seq,
            })
        }
    }
}

/// Dibuja un recuadro de video: la imagen si hay, o un texto centrado si no.
fn video_box(ui: &mut egui::Ui, box_size: egui::Vec2, tex: Option<&VideoTexture>, placeholder: impl FnOnce(&mut egui::Ui)) {
    ui.group(|ui| {
        ui.set_min_size(box_size);
        ui.vertical_centered(|ui| match tex {
            Some(t) => {
                let img_size = t.handle.size_vec2();
                let scale = (box_size.x / img_size.x).min(box_size.y / img_size.y);
                ui.add_space(((box_size.y - img_size.y * scale) / 2.0).max(0.0));
                ui.add(egui::Image::new(&t.handle).fit_to_exact_size(img_size * scale));
            }
            None => {
                ui.add_space(box_size.y / 2.0 - 20.0);
                placeholder(ui);
            }
        });
    });
}

impl eframe::App for RedesApp {
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        // Cerrar la ventana cuelga la llamada (envía LEAVE a los demás).
        if let Some(e) = self.engine.take() {
            e.hangup();
        }
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_engine(ctx);

        // --- CONFIGURACIÓN DE ESTÉTICA: AMARILLO PASTEL Y BOTONES CLAROS ---
        let mut style = (*ctx.style()).clone();

        // Forzar tema visual base claro para evitar que los widgets hereden tonos oscuros
        style.visuals = egui::Visuals::light();

        let bg_pastel = egui::Color32::from_rgb(255, 253, 235);    // Fondo general amarillo pastel muy suave
        let panel_bg = egui::Color32::from_rgb(255, 250, 220);     // Fondo interno de cuadros y contenedores
        let text_dark = egui::Color32::from_rgb(40, 40, 40);       // Texto principal oscuro para alta nitidez
        let border_yellow = egui::Color32::from_rgb(220, 200, 130); // Bordes en tono cálido
        let btn_inactive = egui::Color32::from_rgb(250, 230, 150); // Botón amarillo pastel visible y claro
        let btn_hover = egui::Color32::from_rgb(235, 210, 120);    // Color al pasar el cursor
        let input_bg = egui::Color32::from_rgb(255, 255, 255);     // Fondo blanco limpio para inputs y consola

        // Aplicar colores globales
        style.visuals.window_fill = bg_pastel;
        style.visuals.panel_fill = bg_pastel;
        style.visuals.override_text_color = Some(text_dark);

        // Estilos limpios para los botones (Inactivos, Hover y Activos)
        style.visuals.widgets.inactive.bg_fill = btn_inactive;
        style.visuals.widgets.inactive.bg_stroke = egui::Stroke::new(1.0, border_yellow);
        style.visuals.widgets.inactive.fg_stroke = egui::Stroke::new(1.0, text_dark);

        style.visuals.widgets.hovered.bg_fill = btn_hover;
        style.visuals.widgets.hovered.bg_stroke = egui::Stroke::new(1.5, text_dark);
        style.visuals.widgets.hovered.fg_stroke = egui::Stroke::new(1.5, text_dark);

        style.visuals.widgets.active.bg_fill = egui::Color32::from_rgb(210, 180, 90);
        style.visuals.widgets.active.fg_stroke = egui::Stroke::new(1.5, text_dark);

        // Contenedores y paneles
        style.visuals.widgets.noninteractive.bg_fill = panel_bg;
        style.visuals.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0, border_yellow);
        style.visuals.widgets.noninteractive.fg_stroke = egui::Stroke::new(1.0, text_dark);

        // Estilos específicos para campos de texto (Inputs) y consola
        style.visuals.extreme_bg_color = input_bg;

        ctx.set_style(style);
        // -----------------------------------------------------------

        let active = self.engine.is_some();

        // Barra superior con título y estado de conexión real
        egui::TopBottomPanel::top("top_bar").show(ctx, |ui| {
            ui.add_space(5.0);
            ui.horizontal(|ui| {
                ui.heading("RedesCall [UDP & TCP/IP]");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    match &self.engine {
                        Some(e) => {
                            let addr = e.local_addr().map(|a| a.to_string()).unwrap_or_default();
                            ui.colored_label(
                                egui::Color32::from_rgb(0, 130, 0),
                                format!("● Socket Activo ({addr}) - {}", e.mode().name()),
                            );
                        }
                        None => {
                            ui.colored_label(egui::Color32::from_rgb(170, 30, 30), "● Sin Conexión Establecida");
                        }
                    }
                });
            });
            ui.add_space(5.0);
        });

        // Panel lateral derecho (Controles de red y consola de logs)
        egui::SidePanel::right("right_panel").default_width(300.0).show(ctx, |ui| {
            ui.add_space(10.0);
            ui.heading("Panel de Red UDP");
            ui.separator();

            // Los parámetros de conexión se bloquean durante la llamada.
            ui.add_enabled_ui(!active, |ui| {
                ui.label("Usuario:");
                ui.text_edit_singleline(&mut self.username);

                ui.add_space(10.0);
                ui.label("Modo de Transmisión:");
                let modes = ["Client-to-Server", "Unicast (P2P)", "Broadcast"];
                egui::ComboBox::from_label("")
                    .selected_text(modes[self.selected_mode])
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.selected_mode, 0, modes[0]);
                        ui.selectable_value(&mut self.selected_mode, 1, modes[1]);
                        ui.selectable_value(&mut self.selected_mode, 2, modes[2]);
                    });

                ui.add_space(10.0);
                ui.label(match self.selected_mode {
                    0 => "IP del Servidor:",
                    1 => "IP del otro cliente:",
                    _ => "IP de difusión (ej. 192.168.1.255):",
                });
                ui.text_edit_singleline(&mut self.target_ip);

                ui.add_space(10.0);
                ui.label(if self.selected_mode == 1 { "Puerto UDP remoto:" } else { "Puerto UDP:" });
                ui.text_edit_singleline(&mut self.port_input);

                if self.selected_mode == 1 {
                    ui.add_space(10.0);
                    ui.label("Puerto UDP local:");
                    ui.text_edit_singleline(&mut self.local_port_input);
                }
            });

            ui.add_space(15.0);
            if ui.add_enabled(!active, egui::Button::new("Iniciar Transmisión")).clicked() {
                self.start_call();
            }

            ui.add_space(20.0);
            ui.label("Estado de Sockets / Paquetes:");
            if !self.stats_line.is_empty() {
                ui.small(&self.stats_line);
            }

            // Consola de logs real
            egui::ScrollArea::vertical().max_height(220.0).stick_to_bottom(true).show(ui, |ui| {
                ui.add(
                    egui::TextEdit::multiline(&mut self.log_output)
                        .code_editor()
                        .desired_width(f32::INFINITY)
                );
            });
        });

        // Panel Central (Cámaras y botones inferiores)
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.columns(2, |columns| {
                // Columna Izquierda: Vista Remota
                columns[0].vertical_centered(|ui| {
                    ui.add_space(10.0);
                    let size = ui.available_size();
                    let box_size = egui::vec2(size.x - 10.0, size.y - 65.0);
                    video_box(ui, box_size, self.remote_tex.as_ref(), |ui| {
                        if active {
                            ui.label("Esperando video del otro participante...");
                        } else {
                            ui.colored_label(egui::Color32::DARK_GRAY, "Esperando flujo de video UDP (Remoto)...\n(Sin conexión establecida)");
                        }
                    });
                });

                // Columna Derecha: Vista Local
                columns[1].vertical_centered(|ui| {
                    ui.add_space(10.0);
                    let size = ui.available_size();
                    let box_size = egui::vec2(size.x - 10.0, size.y - 65.0);
                    let tex = if self.is_cam_off { None } else { self.local_tex.as_ref() };
                    video_box(ui, box_size, tex, |ui| {
                        if self.is_cam_off {
                            ui.colored_label(egui::Color32::from_rgb(170, 30, 30), "Cámara Local Apagada");
                        } else {
                            ui.label("Cámara Local Activa\n(Listo para transmitir)");
                        }
                    });
                });
            });

            ui.add_space(10.0);

            // Botones inferiores de control de llamada
            ui.horizontal(|ui| {
                let mute_label = if self.is_muted { "Activar Mic" } else { "Mute Mic" };
                if ui.button(mute_label).clicked() {
                    self.is_muted = !self.is_muted;
                    if let Some(e) = &self.engine {
                        e.set_muted(self.is_muted);
                    }
                }

                if ui.button("Colgar").clicked() {
                    self.hang_up();
                }

                let cam_label = if self.is_cam_off { "Encender Cam" } else { "Apagar Cam" };
                if ui.button(cam_label).clicked() {
                    self.is_cam_off = !self.is_cam_off;
                    if let Some(e) = &self.engine {
                        e.set_camera_enabled(!self.is_cam_off);
                    }
                }
            });
        });
    }
}
