use eframe::egui;
use eframe::egui::{Key, PointerButton};

use crate::tga::{self, ParsedTga};

pub struct ViewerApp {
    current_path: Option<String>,
    parsed: Option<ParsedTga>,
    error_message: Option<String>,

    base_texture: Option<egui::TextureHandle>,
    overlay_texture: Option<egui::TextureHandle>,

    show_draft_overlay: bool,
    overlay_alpha: u8,

    // --- パン・ズーム ---
    /// 画像(拡大前)の左上を、ビューポート左上からどれだけずらして描画するか(スクリーン座標系)
    pan: egui::Vec2,
    /// 拡大率
    zoom: f32,
    /// Ctrl+Space+左ドラッグでズームしている間、ズーム開始時点のカーソル位置(スクリーン座標)を
    /// 保持しておくためのアンカー。ドラッグ中は常にこの位置を基準にズームする
    /// (ドラッグ中のカーソル移動には追従させない)。
    zoom_drag_anchor: Option<egui::Pos2>,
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
            pan: egui::Vec2::ZERO,
            zoom: 1.0,
            zoom_drag_anchor: None,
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

    /// アンカー点(スクリーン座標)を固定したまま拡大率を変更する。
    /// アンカーの直下にあった画像上の点が、ズーム後も同じスクリーン位置に来るよう
    /// pan を調整する。
    fn zoom_at(&mut self, anchor_screen: egui::Pos2, viewport_min: egui::Pos2, new_zoom: f32) {
        let new_zoom = new_zoom.clamp(0.05, 40.0);
        if new_zoom == self.zoom {
            return;
        }
        // アンカーの「拡大前の画像ローカル座標」を求める
        let image_local = (anchor_screen - (viewport_min + self.pan)) / self.zoom;
        self.zoom = new_zoom;
        // 同じ画像ローカル座標が、新しいズームでも同じスクリーン位置に来るようpanを再計算
        self.pan = (anchor_screen - viewport_min) - image_local * self.zoom;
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

                ui.separator();
                ui.label(format!("{:.0}%", self.zoom * 100.0));
                ui.weak("パン: Space+左drag / 中drag　ズーム: ホイール / Ctrl+Space+左drag(上下)");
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

                let Some(base_tex) = self.base_texture.clone() else {
                    ui.centered_and_justified(|ui| {
                        ui.label("「開く…」からTGAファイルを選択してください");
                    });
                    return;
                };

                let viewport_rect = ui.available_rect_before_wrap();
                let response =
                    ui.interact(viewport_rect, ui.id().with("pan_zoom_area"), egui::Sense::click_and_drag());

                let space_held = ui.input(|i| i.key_down(Key::Space));
                let ctrl_held = ui.input(|i| i.modifiers.ctrl);

                // --- ホイールズーム(カーソル位置を中心に、毎フレームのポインタ位置に追従) ---
                let scroll = ui.input(|i| i.raw_scroll_delta.y);
                if scroll != 0.0 {
                    if let Some(hover_pos) = response.hover_pos() {
                        let factor = (scroll * 0.0015).exp();
                        let new_zoom = self.zoom * factor;
                        self.zoom_at(hover_pos, viewport_rect.min, new_zoom);
                    }
                }

                // --- 中ボタンドラッグ: 常にパン ---
                if response.dragged_by(PointerButton::Middle) {
                    self.pan += response.drag_delta();
                }

                // --- Ctrl+Space+左ドラッグ(上下): ドラッグ開始位置をアンカーにズーム ---
                if space_held && ctrl_held && response.dragged_by(PointerButton::Primary) {
                    let anchor = *self.zoom_drag_anchor.get_or_insert_with(|| {
                        response
                            .interact_pointer_pos()
                            .unwrap_or(viewport_rect.center())
                    });
                    let dy = response.drag_delta().y;
                    // 上ドラッグ(dy<0)でズームイン、下ドラッグ(dy>0)でズームアウト
                    let factor = (-dy * 0.01).exp();
                    let new_zoom = self.zoom * factor;
                    self.zoom_at(anchor, viewport_rect.min, new_zoom);
                } else {
                    // ズームドラッグ中でなければアンカーを解除し、次回ドラッグ開始時に
                    // 新しいアンカーが取得されるようにする
                    self.zoom_drag_anchor = None;
                }

                // --- Space + 左ドラッグ(Ctrl無し): パン ---
                if space_held && !ctrl_held && response.dragged_by(PointerButton::Primary) {
                    self.pan += response.drag_delta();
                }

                // --- 描画 ---
                let painter = ui.painter_at(viewport_rect);
                painter.rect_filled(viewport_rect, 0.0, egui::Color32::WHITE);

                let image_size = base_tex.size_vec2() * self.zoom;
                let image_rect = egui::Rect::from_min_size(viewport_rect.min + self.pan, image_size);

                painter.image(
                    base_tex.id(),
                    image_rect,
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
                        painter.image(
                            overlay_tex.id(),
                            image_rect,
                            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                            tint,
                        );
                    }
                }
            });
    }
}
