//! Modern dark-themed desktop UI for PixelAlexMonitorHost.
//! Opens into basic settings + a Connect/Disconnect button, live telemetry,
//! live Sound toggle switch, and color-coded real-time activity log.

use std::sync::atomic::Ordering;
use std::sync::Arc;

use eframe::egui::{
    self, Align, Color32, FontFamily, FontId, Frame, Layout, Margin, RichText, Rounding,
    ScrollArea, Sense, Stroke, Vec2,
};

use crate::capture::enumerate_outputs;
use crate::protocol::VideoCodec;
use crate::state::{ConnectionState, LogLevel, SharedState};

// Obsidian / Graphite dark palette
const BG_APP: Color32 = Color32::from_rgb(13, 17, 23);         // #0D1117
const BG_CARD: Color32 = Color32::from_rgb(22, 27, 34);        // #161B22
const BG_PANEL: Color32 = Color32::from_rgb(9, 12, 16);        // #090C10
const BG_PILL: Color32 = Color32::from_rgb(28, 35, 45);        // #1C232D
const BORDER_SUBTLE: Color32 = Color32::from_rgb(42, 49, 60);  // #2A313C
const TEXT_PRIMARY: Color32 = Color32::from_rgb(235, 240, 247);
const TEXT_MUTED: Color32 = Color32::from_rgb(139, 148, 158);
const ACCENT_CYAN: Color32 = Color32::from_rgb(56, 189, 248);  // #38BDF8
const ACCENT_GREEN: Color32 = Color32::from_rgb(45, 212, 191); // #2DD4BF
const ACCENT_AMBER: Color32 = Color32::from_rgb(245, 158, 11); // #F59E0B
const ACCENT_ROSE: Color32 = Color32::from_rgb(244, 63, 94);   // #F43F5E
const ACCENT_VIOLET: Color32 = Color32::from_rgb(167, 139, 250);

const APP_ICON_PNG: &[u8] = include_bytes!("../assets/icon_64.png");

fn load_window_icon() -> Option<Arc<egui::IconData>> {
    eframe::icon_data::from_png_bytes(APP_ICON_PNG)
        .ok()
        .map(Arc::new)
}

pub fn run_gui(state: Arc<SharedState>, port: u16) -> Result<(), String> {
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("PixelAlexMonitorHost")
        .with_inner_size([620.0, 600.0])
        .with_min_inner_size([520.0, 480.0])
        .with_resizable(true);

    if let Some(icon) = load_window_icon() {
        viewport = viewport.with_icon(icon);
    }

    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    let state_clone = Arc::clone(&state);
    let res = eframe::run_native(
        "PixelAlexMonitorHost",
        options,
        Box::new(move |cc| {
            apply_dark_theme(&cc.egui_ctx);
            state_clone.set_egui_ctx(cc.egui_ctx.clone());
            Ok(Box::new(HostApp {
                state: state_clone,
                port,
                auto_scroll: true,
                copied_notice_frames: 0,
            }))
        }),
    )
    .map_err(|e| format!("GUI failed to start: {e}"));

    state.shutdown_requested.store(true, Ordering::Relaxed);
    res
}

struct HostApp {
    state: Arc<SharedState>,
    port: u16,
    auto_scroll: bool,
    copied_notice_frames: u32,
}

impl eframe::App for HostApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let snap = self.state.telemetry_snapshot();
        let logs = self.state.logs_snapshot();
        let is_active = self.state.is_connect_requested();
        let cur_bitrate = self.state.bitrate_bps();

        egui::CentralPanel::default()
            .frame(Frame::none().fill(BG_APP).inner_margin(Margin::same(16.0)))
            .show(ctx, |ui| {
                // ── Header Bar ─────────────────────────────────────────────
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new("PixelAlexMonitorHost")
                                .size(20.0)
                                .strong()
                                .color(TEXT_PRIMARY),
                        );
                        ui.label(
                            RichText::new(format!(
                                "Zero-Buffering USB 3.2 Monitor  ·  {:.0} Mbps  ·  Port {}",
                                cur_bitrate as f64 / 1_000_000.0,
                                self.port
                            ))
                            .size(11.5)
                            .color(TEXT_MUTED),
                        );
                    });

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        status_badge(ui, &snap.connection);
                    });
                });

                ui.add_space(12.0);

                // ── Primary Connect / Disconnect Action Card ───────────────
                card_frame().show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.label(
                                RichText::new("Connection Control")
                                    .size(14.0)
                                    .strong()
                                    .color(TEXT_PRIMARY),
                            );
                            let sub = match &snap.connection {
                                ConnectionState::Disconnected => {
                                    "Configure settings below and click Connect to start streaming"
                                        .to_string()
                                }
                                ConnectionState::WaitingForUsb => {
                                    "Plug in Galaxy Tab S9 via USB 3.2 cable with USB Debugging enabled"
                                        .to_string()
                                }
                                ConnectionState::WaitingForApp { serial } => format!(
                                    "Device {serial} detected — open PixelAlexMonitor on tablet"
                                ),
                                ConnectionState::Streaming { serial } => {
                                    format!("Streaming live to {serial} over ADB USB tunnel")
                                }
                                ConnectionState::Error(msg) => msg.clone(),
                            };
                            ui.label(RichText::new(sub).size(11.5).color(TEXT_MUTED));
                        });

                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if connect_button(ui, is_active).clicked() {
                                self.state.set_connect_requested(!is_active);
                            }
                        });
                    });
                });

                ui.add_space(10.0);

                // ── Telemetry Strip ────────────────────────────────────────
                ui.columns(3, |cols| {
                    metric_card(
                        &mut cols[0],
                        "DISPLAY",
                        &snap.resolution,
                        &snap.display_label,
                        ACCENT_CYAN,
                    );
                    let rate_val = if snap.fps > 0.1 {
                        format!("{:.1} fps", snap.fps)
                    } else {
                        "—".to_string()
                    };
                    let rate_sub = if snap.mbps > 0.1 {
                        format!("{:.1} Mbps live", snap.mbps)
                    } else {
                        "Idle".to_string()
                    };
                    metric_card(
                        &mut cols[1],
                        "THROUGHPUT",
                        &rate_val,
                        &rate_sub,
                        ACCENT_GREEN,
                    );
                    let codec_title = match self.state.selected_codec() {
                        VideoCodec::H264 => "H.264 HW",
                        VideoCodec::Hevc => "HEVC HW",
                    };
                    metric_card(
                        &mut cols[2],
                        "ENCODER",
                        codec_title,
                        &snap.encoder_name,
                        ACCENT_VIOLET,
                    );
                });

                ui.add_space(10.0);

                // ── Basic Settings Card (Display, Codec, Bitrate, Sound) ───
                card_frame().show(ui, |ui| {
                    // Row 1: Display selector + Codec pills
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Display").size(12.0).color(TEXT_MUTED));
                        let cur_out = self.state.selected_output();
                        let cur_label = match cur_out {
                            None => "Auto (Virtual/Secondary)".to_string(),
                            Some(idx) => snap
                                .outputs
                                .iter()
                                .find(|o| o.global_index == idx)
                                .map(|o| {
                                    format!(
                                        "[{}] {} ({}x{} @ {}Hz)",
                                        o.global_index, o.device_name, o.width, o.height, o.refresh_hz
                                    )
                                })
                                .unwrap_or_else(|| format!("Display [{idx}]")),
                        };

                        egui::ComboBox::from_id_salt("display_selector")
                            .selected_text(RichText::new(cur_label).size(12.0).color(TEXT_PRIMARY))
                            .width(235.0)
                            .show_ui(ui, |ui| {
                                if ui
                                    .selectable_label(cur_out.is_none(), "Auto (Virtual/Secondary)")
                                    .clicked()
                                {
                                    self.state.set_selected_output(None);
                                }
                                for o in &snap.outputs {
                                    let lbl = format!(
                                        "[{}] {} ({}x{} @ {}Hz){}",
                                        o.global_index,
                                        o.device_name,
                                        o.width,
                                        o.height,
                                        o.refresh_hz,
                                        if o.is_primary { " [Primary]" } else { "" }
                                    );
                                    if ui
                                        .selectable_label(cur_out == Some(o.global_index), lbl)
                                        .clicked()
                                    {
                                        self.state.set_selected_output(Some(o.global_index));
                                    }
                                }
                            });

                        if subtle_button(ui, "Refresh").clicked() {
                            if let Ok(list) = enumerate_outputs() {
                                let count = list.len();
                                self.state.update_telemetry(|t| t.outputs = list);
                                self.state.log(
                                    LogLevel::Info,
                                    "DXGI",
                                    &format!("Refreshed displays ({count} found)"),
                                );
                            }
                        }

                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let cur_codec = self.state.selected_codec();
                            if option_pill(ui, "HEVC", cur_codec == VideoCodec::Hevc, 54.0).clicked()
                            {
                                self.state.set_selected_codec(VideoCodec::Hevc);
                            }
                            if option_pill(ui, "H.264", cur_codec == VideoCodec::H264, 54.0).clicked()
                            {
                                self.state.set_selected_codec(VideoCodec::H264);
                            }
                        });
                    });

                    ui.add_space(8.0);

                    // Row 2: Bitrate preset pills
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Bitrate").size(12.0).color(TEXT_MUTED));
                        for (label, bps) in [
                            ("80 Mbps", 80_000_000u32),
                            ("120 Mbps", 120_000_000u32),
                            ("150 Mbps", 150_000_000u32),
                        ] {
                            if option_pill(ui, label, cur_bitrate == bps, 74.0).clicked() {
                                self.state.set_bitrate_bps(bps);
                            }
                        }
                    });

                    ui.add_space(8.0);
                    ui.separator();
                    ui.add_space(8.0);

                    // Row 3: Live USB Audio Loopback switch
                    ui.horizontal(|ui| {
                        let mut audio_on = self.state.is_audio_enabled();
                        ui.vertical(|ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new("USB Audio Loopback")
                                        .size(13.5)
                                        .strong()
                                        .color(TEXT_PRIMARY),
                                );
                                ui.add_space(6.0);
                                let pill_color = if audio_on { ACCENT_GREEN } else { TEXT_MUTED };
                                let pill_text = if audio_on {
                                    if snap.audio_active {
                                        "LIVE"
                                    } else {
                                        "ON"
                                    }
                                } else {
                                    "OFF"
                                };
                                Frame::none()
                                    .fill(pill_color.linear_multiply(0.16))
                                    .rounding(Rounding::same(10.0))
                                    .inner_margin(Margin::symmetric(7.0, 1.5))
                                    .show(ui, |ui| {
                                        ui.label(
                                            RichText::new(pill_text)
                                                .size(10.0)
                                                .strong()
                                                .color(pill_color),
                                        );
                                    });
                            });
                            ui.label(
                                RichText::new(if audio_on {
                                    "48 kHz 16-bit Stereo PCM · WASAPI Loopback · Low-Latency FastTrack"
                                } else {
                                    "Muted — zero audio packets transmitted"
                                })
                                .size(11.0)
                                .color(TEXT_MUTED),
                            );
                        });

                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if pill_toggle(ui, &mut audio_on).changed() {
                                self.state.set_audio_enabled(audio_on);
                            }
                        });
                    });
                });

                ui.add_space(10.0);

                // ── Live Log Console Card ──────────────────────────────────
                card_frame().show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("Activity Log")
                                .size(13.0)
                                .strong()
                                .color(TEXT_PRIMARY),
                        );
                        ui.label(
                            RichText::new(format!("({})", logs.len()))
                                .size(11.5)
                                .color(TEXT_MUTED),
                        );

                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if subtle_button(ui, "Clear").clicked() {
                                self.state.clear_logs();
                            }
                            let copy_lbl = if self.copied_notice_frames > 0 {
                                self.copied_notice_frames -= 1;
                                "Copied"
                            } else {
                                "Copy"
                            };
                            if subtle_button(ui, copy_lbl).clicked() {
                                let text: String = logs
                                    .iter()
                                    .map(|e| format!("{} [{}] {}", e.time, e.tag, e.message))
                                    .collect::<Vec<_>>()
                                    .join("\n");
                                ctx.copy_text(text);
                                self.copied_notice_frames = 30;
                            }
                            ui.checkbox(
                                &mut self.auto_scroll,
                                RichText::new("Auto-scroll").size(11.5).color(TEXT_MUTED),
                            );
                        });
                    });

                    ui.add_space(6.0);

                    let avail_h = ui.available_height().max(110.0);
                    Frame::none()
                        .fill(BG_PANEL)
                        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                        .rounding(Rounding::same(8.0))
                        .inner_margin(Margin::same(10.0))
                        .show(ui, |ui| {
                            ui.set_min_height(avail_h - 22.0);
                            ScrollArea::vertical()
                                .auto_shrink([false, false])
                                .stick_to_bottom(self.auto_scroll)
                                .show(ui, |ui| {
                                    ui.spacing_mut().item_spacing.y = 3.0;
                                    for entry in &logs {
                                        ui.horizontal_wrapped(|ui| {
                                            ui.spacing_mut().item_spacing.x = 6.0;
                                            ui.label(
                                                RichText::new(&entry.time)
                                                    .font(FontId::new(11.5, FontFamily::Monospace))
                                                    .color(Color32::from_rgb(90, 99, 112)),
                                            );
                                            let tag_color = tag_accent(&entry.tag, entry.level);
                                            ui.label(
                                                RichText::new(format!("[{}]", entry.tag))
                                                    .font(FontId::new(11.5, FontFamily::Monospace))
                                                    .strong()
                                                    .color(tag_color),
                                            );
                                            let msg_color = match entry.level {
                                                LogLevel::Error => ACCENT_ROSE,
                                                LogLevel::Warn => ACCENT_AMBER,
                                                LogLevel::Info => TEXT_PRIMARY,
                                            };
                                            ui.label(
                                                RichText::new(&entry.message)
                                                    .font(FontId::new(11.5, FontFamily::Monospace))
                                                    .color(msg_color),
                                            );
                                        });
                                    }
                                });
                        });
                });
            });
    }
}

fn apply_dark_theme(ctx: &egui::Context) {
    ctx.set_theme(egui::Theme::Dark);
    let mut visuals = egui::Visuals::dark();
    visuals.window_fill = BG_APP;
    visuals.panel_fill = BG_APP;
    visuals.extreme_bg_color = BG_PANEL;
    visuals.faint_bg_color = BG_CARD;
    visuals.widgets.noninteractive.bg_fill = BG_CARD;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, BORDER_SUBTLE);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
    visuals.widgets.inactive.bg_fill = BG_PILL;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, BORDER_SUBTLE);
    visuals.widgets.hovered.bg_fill = Color32::from_rgb(38, 47, 60);
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, ACCENT_CYAN);
    visuals.widgets.active.bg_fill = Color32::from_rgb(44, 56, 72);
    visuals.selection.bg_fill = ACCENT_CYAN.linear_multiply(0.28);
    visuals.selection.stroke = Stroke::new(1.0_f32, ACCENT_CYAN);
    ctx.set_visuals(visuals);
}

fn card_frame() -> Frame {
    Frame::none()
        .fill(BG_CARD)
        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
        .rounding(Rounding::same(10.0))
        .inner_margin(Margin::same(13.0))
}

fn connect_button(ui: &mut egui::Ui, is_active: bool) -> egui::Response {
    if is_active {
        ui.add(
            egui::Button::new(
                RichText::new("Disconnect")
                    .size(13.5)
                    .strong()
                    .color(Color32::WHITE),
            )
            .fill(ACCENT_ROSE)
            .stroke(Stroke::new(1.0_f32, Color32::from_rgb(251, 113, 133)))
            .rounding(Rounding::same(8.0))
            .min_size(Vec2::new(124.0, 36.0)),
        )
    } else {
        ui.add(
            egui::Button::new(
                RichText::new("Connect")
                    .size(13.5)
                    .strong()
                    .color(Color32::from_rgb(9, 13, 18)),
            )
            .fill(ACCENT_GREEN)
            .stroke(Stroke::new(1.0_f32, ACCENT_CYAN))
            .rounding(Rounding::same(8.0))
            .min_size(Vec2::new(124.0, 36.0)),
        )
    }
}

fn status_badge(ui: &mut egui::Ui, state: &ConnectionState) {
    let (dot_color, label) = match state {
        ConnectionState::Disconnected => (TEXT_MUTED, "READY".to_string()),
        ConnectionState::Streaming { serial } => (ACCENT_GREEN, format!("STREAMING · {serial}")),
        ConnectionState::WaitingForApp { serial } => {
            (ACCENT_CYAN, format!("WAITING APP · {serial}"))
        }
        ConnectionState::WaitingForUsb => (ACCENT_AMBER, "WAITING FOR USB".to_string()),
        ConnectionState::Error(_) => (ACCENT_ROSE, "ERROR".to_string()),
    };

    Frame::none()
        .fill(dot_color.linear_multiply(0.14))
        .stroke(Stroke::new(1.0_f32, dot_color.linear_multiply(0.45)))
        .rounding(Rounding::same(14.0))
        .inner_margin(Margin::symmetric(10.0, 5.0))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let (rect, _) = ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                ui.painter().circle_filled(rect.center(), 4.0, dot_color);
                ui.label(RichText::new(label).size(11.5).strong().color(dot_color));
            });
        });
}

fn metric_card(ui: &mut egui::Ui, title: &str, value: &str, subtitle: &str, accent: Color32) {
    Frame::none()
        .fill(BG_CARD)
        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
        .rounding(Rounding::same(10.0))
        .inner_margin(Margin::symmetric(12.0, 9.0))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(RichText::new(title).size(10.0).strong().color(accent));
            ui.add_space(2.0);
            ui.label(
                RichText::new(value)
                    .size(15.5)
                    .strong()
                    .color(TEXT_PRIMARY),
            );
            ui.label(RichText::new(subtitle).size(11.0).color(TEXT_MUTED));
        });
}

/// Custom animated dark pill switch for the Sound toggle.
fn pill_toggle(ui: &mut egui::Ui, on: &mut bool) -> egui::Response {
    let desired_size = Vec2::new(48.0, 26.0);
    let (rect, mut response) = ui.allocate_exact_size(desired_size, Sense::click());
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }

    let how_on = ui.ctx().animate_bool_responsive(response.id, *on);
    let radius = 0.5 * rect.height();
    let track_bg = Color32::from_rgb(
        lerp_u8(46, ACCENT_GREEN.r(), how_on),
        lerp_u8(54, ACCENT_GREEN.g(), how_on),
        lerp_u8(66, ACCENT_GREEN.b(), how_on),
    );
    let track_stroke = if response.hovered() {
        Stroke::new(1.2_f32, ACCENT_CYAN)
    } else {
        Stroke::new(1.0_f32, BORDER_SUBTLE)
    };
    ui.painter().rect(rect, radius, track_bg, track_stroke);

    let circle_x = egui::lerp((rect.left() + radius)..=(rect.right() - radius), how_on);
    let center = egui::pos2(circle_x, rect.center().y);
    ui.painter()
        .circle_filled(center, radius - 3.5, Color32::WHITE);

    response
}

fn option_pill(ui: &mut egui::Ui, label: &str, active: bool, min_w: f32) -> egui::Response {
    let fill = if active {
        ACCENT_CYAN.linear_multiply(0.22)
    } else {
        BG_PILL
    };
    let stroke = if active {
        Stroke::new(1.0_f32, ACCENT_CYAN)
    } else {
        Stroke::new(1.0_f32, BORDER_SUBTLE)
    };
    let text_color = if active { ACCENT_CYAN } else { TEXT_MUTED };
    ui.add(
        egui::Button::new(RichText::new(label).size(11.5).strong().color(text_color))
            .fill(fill)
            .stroke(stroke)
            .rounding(Rounding::same(6.0))
            .min_size(Vec2::new(min_w, 24.0)),
    )
}

fn subtle_button(ui: &mut egui::Ui, label: &str) -> egui::Response {
    ui.add(
        egui::Button::new(RichText::new(label).size(11.5).color(TEXT_PRIMARY))
            .fill(BG_PILL)
            .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
            .rounding(Rounding::same(6.0))
            .min_size(Vec2::new(0.0, 22.0)),
    )
}

fn tag_accent(tag: &str, level: LogLevel) -> Color32 {
    if level == LogLevel::Error {
        return ACCENT_ROSE;
    }
    if level == LogLevel::Warn {
        return ACCENT_AMBER;
    }
    match tag {
        "USB" | "ADB" => ACCENT_CYAN,
        "AUDIO" => ACCENT_GREEN,
        "ENC" => ACCENT_VIOLET,
        "DXGI" => Color32::from_rgb(96, 165, 250),
        "STREAM" => TEXT_MUTED,
        _ => TEXT_MUTED,
    }
}

fn lerp_u8(a: u8, b: u8, t: f32) -> u8 {
    (a as f32 + (b as f32 - a as f32) * t).round().clamp(0.0, 255.0) as u8
}
