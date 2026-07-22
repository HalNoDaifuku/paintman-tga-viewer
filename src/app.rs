use eframe::egui;

use crate::tga::{self, ParsedTga};

pub struct ViewerApp {
    current_path: Option<String>,
    parsed: Option<ParsedTga>,
    error_message: Option<String>,

    base_texture: Option<egui::TextureHandle>,
    overlay_texture: Option<egui::TextureHandle>,

    show_draft_overlay: bool,
    overlay_alpha: u8,

    // パン・ズーム
    zoom: f32,
    pan: egui::Vec2,
}

impl Default for ViewerApp {
    fn default() -> Self {
        Self {
            current_path: None,
            parsed: None,
            error_message: None,
            base_texture: None,
            overlay_texture: None,
            show_draft_overlay: true,
            overlay_alpha: 160,
            zoom: 1.0,
            pan: egui::Vec2::ZERO,
        }
    }
}

impl ViewerApp {
    fn open_file(&mut self, path: std::path::PathBuf, ctx: &egui::Context) {
        self.error_message = None;
        self.base_texture = None;
        self.overlay_texture = None;
        self.parsed = None;

        let data = match std::fs::read(&path) {
            Ok(d) => d,
            Err(e) => {
                self.error_message = Some(format!("ファイルを読み込めません: {e}"));
                return;
            }
        };

        match tga::parse_tga(&data) {
            Ok(parsed) => {
                self.current_path = Some(path.display().to_string());
                self.load_textures(&parsed, ctx);
                self.parsed = Some(parsed);
            }
            Err(e) => {
                self.error_message = Some(format!("TGA解析エラー: {e}"));
            }
        }
    }

    fn load_textures(&mut self, parsed: &ParsedTga, ctx: &egui::Context) {
        let w = parsed.image.width as usize;
        let h = parsed.image.height as usize;

        let base_image = egui::ColorImage::from_rgba_unmultiplied([w, h], &parsed.image.rgba);
        self.base_texture = Some(ctx.load_texture(
            "base_image",
            base_image,
            egui::TextureOptions::NEAREST,
        ));

        // 下書きレイヤーのオーバーレイテクスチャを作成
        // (キャンバスと同サイズ。各タイル固有の色でストローク部分だけ着色、
        // それ以外は完全透明)
        if let Some(draft) = &parsed.draft_layer {
            let mut overlay_rgba = vec![0u8; w * h * 4];
            for tile in &draft.tiles {
                let (tr, tg, tb) = tile.color;
                for ty in 0..tile.h {
                    let canvas_y = tile.y + ty;
                    if canvas_y as usize >= h {
                        continue;
                    }
                    for tx in 0..tile.w {
                        let canvas_x = tile.x + tx;
                        if canvas_x as usize >= w {
                            continue;
                        }
                        if tile.is_stroke_at(tx, ty) {
                            let idx = (canvas_y as usize * w + canvas_x as usize) * 4;
                            overlay_rgba[idx] = tr;
                            overlay_rgba[idx + 1] = tg;
                            overlay_rgba[idx + 2] = tb;
                            overlay_rgba[idx + 3] = 255; // A (実際の見た目の濃さはtintで調整)
                        }
                    }
                }
            }
            let overlay_image = egui::ColorImage::from_rgba_unmultiplied([w, h], &overlay_rgba);
            self.overlay_texture = Some(ctx.load_texture(
                "draft_overlay",
                overlay_image,
                egui::TextureOptions::NEAREST,
            ));
        }
    }
}

impl eframe::App for ViewerApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        egui::TopBottomPanel::top("toolbar").show(ctx, |ui| {
            ui.horizontal(|ui| {
                if ui.button("開く…").clicked() {
                    if let Some(path) = rfd::FileDialog::new()
                        .add_filter("TGA画像", &["tga"])
                        .pick_file()
                    {
                        self.open_file(path, ctx);
                    }
                }

                if let Some(path) = &self.current_path {
                    ui.label(path);
                }

                ui.separator();

                let has_draft = matches!(&self.parsed, Some(p) if p.draft_layer.is_some());
                ui.add_enabled_ui(has_draft, |ui| {
                    ui.checkbox(&mut self.show_draft_overlay, "下書きレイヤーを表示");
                    ui.add(
                        egui::Slider::new(&mut self.overlay_alpha, 0..=255)
                            .text("不透明度"),
                    );
                });

                if let Some(parsed) = &self.parsed {
                    ui.separator();
                    match &parsed.draft_layer {
                        Some(draft) => {
                            ui.colored_label(
                                egui::Color32::from_rgb(200, 60, 60),
                                format!(
                                    "⚠ PaintMan向け出力・下書きレイヤーあり ({}タイル)",
                                    draft.tiles.len()
                                ),
                            );
                        }
                        None => {
                            ui.colored_label(
                                egui::Color32::GRAY,
                                "下書きレイヤーは検出されませんでした",
                            );
                        }
                    }
                }
            });
        });

        // 画像表示エリア全体の背景を白に固定する
        let white_frame = egui::Frame::default().fill(egui::Color32::WHITE);

        egui::CentralPanel::default()
            .frame(white_frame)
            .show(ctx, |ui| {
                if let Some(err) = &self.error_message {
                    ui.colored_label(egui::Color32::RED, err);
                    return;
                }

                let Some(base_tex) = &self.base_texture else {
                    ui.centered_and_justified(|ui| {
                        ui.label("「開く…」からTGAファイルを選択してください");
                    });
                    return;
                };

                // マウスホイールでズーム
                let scroll = ui.input(|i| i.raw_scroll_delta.y);
                if scroll != 0.0 {
                    self.zoom = (self.zoom * (1.0 + scroll * 0.001)).clamp(0.05, 20.0);
                }

                egui::ScrollArea::both().show(ui, |ui| {
                    let size = base_tex.size_vec2() * self.zoom;
                    let (rect, response) =
                        ui.allocate_exact_size(size, egui::Sense::click_and_drag());

                    if response.dragged() {
                        self.pan += response.drag_delta();
                    }

                    // 透明部分が白背景として見えるよう、画像の下に白い矩形を敷く
                    ui.painter().rect_filled(rect, 0.0, egui::Color32::WHITE);

                    ui.painter().image(
                        base_tex.id(),
                        rect,
                        egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                        egui::Color32::WHITE,
                    );

                    if self.show_draft_overlay {
                        if let Some(overlay_tex) = &self.overlay_texture {
                            let tint = egui::Color32::from_rgba_unmultiplied(
                                255,
                                255,
                                255,
                                self.overlay_alpha,
                            );
                            ui.painter().image(
                                overlay_tex.id(),
                                rect,
                                egui::Rect::from_min_max(
                                    egui::pos2(0.0, 0.0),
                                    egui::pos2(1.0, 1.0),
                                ),
                                tint,
                            );
                        }
                    }
                });
            });
    }
}
