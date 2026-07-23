use std::path::{Path, PathBuf};

use eframe::egui;
use eframe::egui::{Key, PointerButton};

use crate::tga::{self, ParsedTga};

/// 同じディレクトリ内にある「連番」ファイル群(例: E_0001.tga, E_0002.tga, ...)。
/// ファイル名の拡張子直前にある数字の並びを連番とみなす。
struct FrameSequence {
    /// 連番順にソート済みのファイルパス一覧
    frames: Vec<PathBuf>,
    /// `frames` の中で現在表示中のもののインデックス
    current_index: usize,
}

/// `path` を含む「連番シーケンス」を、同じフォルダ内のファイルから検出する。
/// 連番と判定できるファイルが `path` 以外に1つも無い場合は None を返す。
fn build_frame_sequence(path: &Path) -> Option<FrameSequence> {
    let dir = path.parent()?;
    let stem = path.file_stem()?.to_str()?;
    let ext = path.extension()?.to_str()?;

    // stem末尾の連続した数字部分を「連番の数字」とみなす
    let digit_start = stem
        .rfind(|c: char| !c.is_ascii_digit())
        .map(|i| i + 1)
        .unwrap_or(0);
    let digit_end = stem.len();
    if digit_start == digit_end {
        return None; // 末尾に数字が無いので連番ファイルとは判定しない
    }
    let prefix = &stem[..digit_start];
    let width = digit_end - digit_start;

    let mut frames: Vec<(u64, PathBuf)> = Vec::new();
    for entry in std::fs::read_dir(dir).ok()? {
        let Ok(entry) = entry else { continue };
        let p = entry.path();
        if p.extension().and_then(|e| e.to_str()) != Some(ext) {
            continue;
        }
        let Some(s) = p.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if !s.starts_with(prefix) {
            continue;
        }
        let rest = &s[prefix.len()..];
        if rest.len() != width || !rest.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        if let Ok(n) = rest.parse::<u64>() {
            frames.push((n, p));
        }
    }

    if frames.len() <= 1 {
        return None; // 自分以外に連番仲間が見つからなければ「連番」とは扱わない
    }
    frames.sort_by_key(|(n, _)| *n);
    let current_index = frames.iter().position(|(_, p)| p.as_path() == path)?;
    Some(FrameSequence {
        frames: frames.into_iter().map(|(_, p)| p).collect(),
        current_index,
    })
}

pub struct ViewerApp {
    current_path: Option<String>,
    parsed: Option<ParsedTga>,
    error_message: Option<String>,

    base_texture: Option<egui::TextureHandle>,
    overlay_texture: Option<egui::TextureHandle>,

    show_draft_overlay: bool,
    overlay_alpha: u8,

    frame_sequence: Option<FrameSequence>,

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
            frame_sequence: None,
            pan: egui::Vec2::ZERO,
            zoom: 1.0,
            zoom_drag_anchor: None,
        }
    }
}

impl ViewerApp {
    /// ファイルダイアログ等、ユーザーが明示的に選んだファイルを開く。
    /// 連番シーケンスもここで検出し直す。
    fn open_file(&mut self, path: PathBuf, ctx: &egui::Context) {
        self.frame_sequence = build_frame_sequence(&path);
        self.load_path(path, ctx);
    }

    /// コマ送り(前後の連番ファイルへの移動)専用。既知の `frame_sequence` は保持したまま
    /// 表示だけを切り替える。
    fn go_to_frame(&mut self, index: usize, ctx: &egui::Context) {
        let Some(seq) = &mut self.frame_sequence else {
            return;
        };
        if index >= seq.frames.len() {
            return;
        }
        seq.current_index = index;
        let path = seq.frames[index].clone();
        self.load_path(path, ctx);
    }

    /// 実際にTGAファイルを読み込み、パースしてテクスチャを作る共通処理。
    fn load_path(&mut self, path: PathBuf, ctx: &egui::Context) {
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
        // --- 左右矢印キーでコマ送り(テキスト入力欄が無いので常時受け付けてよい) ---
        if self.frame_sequence.is_some() {
            let (pressed_left, pressed_right) = ctx.input(|i| {
                (i.key_pressed(Key::ArrowLeft), i.key_pressed(Key::ArrowRight))
            });
            if pressed_left {
                if let Some(seq) = &self.frame_sequence {
                    if seq.current_index > 0 {
                        self.go_to_frame(seq.current_index - 1, ctx);
                    }
                }
            } else if pressed_right {
                if let Some(seq) = &self.frame_sequence {
                    if seq.current_index + 1 < seq.frames.len() {
                        self.go_to_frame(seq.current_index + 1, ctx);
                    }
                }
            }
        }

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

        // --- 連番シーク バー(画面下) ---
        if let Some(seq) = &self.frame_sequence {
            let frame_count = seq.frames.len();
            let mut index = seq.current_index;
            let current_name = seq.frames[index]
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_string();

            egui::TopBottomPanel::bottom("seek_bar").show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if ui.button("◀").clicked() && index > 0 {
                        index -= 1;
                    }

                    let slider = egui::Slider::new(&mut index, 0..=frame_count.saturating_sub(1))
                        .show_value(false);
                    ui.add(slider);

                    if ui.button("▶").clicked() && index + 1 < frame_count {
                        index += 1;
                    }

                    ui.label(format!("{} / {}", index + 1, frame_count));
                    ui.weak(current_name);
                    ui.weak("(← →キーでコマ送り)");
                });
            });

            if index != seq.current_index {
                self.go_to_frame(index, ctx);
            }
        }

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

                // 下書きレイヤーは通常のTGA画像の「下」に描画する。
                // 通常画像側の透明部分(アルファ0)から下書きが透けて見える構成。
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

                painter.image(
                    base_tex.id(),
                    image_rect,
                    egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                    egui::Color32::WHITE,
                );
            });
    }
}
