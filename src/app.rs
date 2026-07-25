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

    // stem末尾の連続した数字部分を「連番の数字」とみなす。
    // 注意: `rfind` はマッチした文字の「開始バイト位置」を返すため、単純に+1すると
    // 日本語などマルチバイト文字の途中を指してしまいパニックする(文字境界違反)。
    // `char_indices` + `len_utf8()` で、その文字の「直後」の正しい境界を求める。
    let digit_start = stem
        .char_indices()
        .rev()
        .find(|(_, c)| !c.is_ascii_digit())
        .map(|(i, c)| i + c.len_utf8())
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
    /// 下書きレイヤーの不透明度(0〜100%)
    overlay_opacity_percent: u8,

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
            overlay_opacity_percent: 50,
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

    /// ファイル選択ダイアログを表示し、選ばれたファイルを開く。
    /// 「開く…」ボタンと `Ctrl+O` ショートカットの両方から呼ばれる共通処理。
    fn open_file_dialog(&mut self, ctx: &egui::Context) {
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("TGA画像", &["tga"])
            .pick_file()
        {
            self.open_file(path, ctx);
        }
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

    /// ツールバー(1行目)の描画
    fn draw_toolbar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.horizontal(|ui| {
            if ui.button("開く…").clicked() {
                self.open_file_dialog(ctx);
            }

            if let Some(path) = &self.current_path {
                ui.label(path);
            }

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
                        ui.colored_label(egui::Color32::GRAY, "下書きレイヤーは検出されませんでした");
                    }
                }
            }
        });
    }

    /// 画面下部のバー。
    /// 連番ファイルの場合は「◀ ▶ x/総数 ファイル名」+ ウィンドウ横幅いっぱいのシーク
    /// バー本体(セグメント方式)を表示する。連番でない場合はこの行自体は出さない。
    /// 「下書きレイヤーを表示」チェック・不透明度・ズーム%表示は、連番の有無に関わらず
    /// 常にこの行の右側に表示する。
    fn draw_bottom_bar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.separator();

        ui.horizontal(|ui| {
            if let Some(seq) = &self.frame_sequence {
                let frame_count = seq.frames.len();
                let current_index = seq.current_index;
                let current_name = seq.frames[current_index]
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("")
                    .to_string();

                if ui.button("◀").clicked() && current_index > 0 {
                    self.go_to_frame(current_index - 1, ctx);
                }
                if ui.button("▶").clicked() {
                    let next = if current_index + 1 < frame_count {
                        current_index + 1
                    } else {
                        0 // 最終フレームで次へ進もうとしたら最初のフレームへループ
                    };
                    self.go_to_frame(next, ctx);
                }
                ui.label(format!("{} / {}", current_index + 1, frame_count));
                ui.weak(current_name);
                ui.separator();
            }

            let has_draft = matches!(&self.parsed, Some(p) if p.draft_layer.is_some());
            ui.add_enabled_ui(has_draft, |ui| {
                ui.checkbox(&mut self.show_draft_overlay, "下書きレイヤーを表示");
                ui.add(
                    egui::Slider::new(&mut self.overlay_opacity_percent, 0..=100)
                        .suffix("%")
                        .text("不透明度"),
                );
            });

            ui.separator();
            ui.label(format!("ズーム : {:.0}%", self.zoom * 100.0));
        });

        // --- シークバー本体(ウィンドウ横幅いっぱい。連番ファイルの場合のみ) ---
        let Some(seq) = &self.frame_sequence else {
            return;
        };
        let frame_count = seq.frames.len();
        let current_index = seq.current_index;

        // 他の行(ツールバーの文字列など)の内容量に引っ張られて `ui.available_width()` が
        // 実際のウィンドウ幅より広く(縮まなく)なることがあるため、ウィンドウの実サイズを
        // 直接 `ctx.input(|i| i.content_rect())` から取得して使う。
        let full_width = ctx.input(|i| i.content_rect()).width();
        let bar_height = 10.0;
        let (rect, response) = ui.allocate_exact_size(
            egui::vec2(full_width, bar_height),
            egui::Sense::click_and_drag(),
        );

        let painter = ui.painter_at(rect);
        // トラック(背景・濃いグレー)
        painter.rect_filled(rect, 2.0, egui::Color32::from_gray(50));

        // 現在フレームのセグメント(幅 = 全体の 1/frame_count・白)
        let seg_width = rect.width() / frame_count as f32;
        let seg_rect = egui::Rect::from_min_size(
            egui::pos2(rect.min.x + seg_width * current_index as f32, rect.min.y),
            egui::vec2(seg_width, rect.height()),
        );
        painter.rect_filled(seg_rect, 2.0, egui::Color32::WHITE);

        // クリック・ドラッグでシーク
        if response.clicked() || response.dragged() {
            if let Some(pos) = response.interact_pointer_pos() {
                let rel_x = (pos.x - rect.min.x).clamp(0.0, (rect.width() - 0.001).max(0.0));
                let idx = ((rel_x / seg_width).floor() as usize).min(frame_count - 1);
                if idx != current_index {
                    self.go_to_frame(idx, ctx);
                }
            }
        }
    }

    /// 画像表示エリア(キャンバス)の描画。パン・ズーム操作もここで処理する。
    fn draw_canvas(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, available_height: f32) {
        let full_width = ctx.input(|i| i.content_rect()).width();

        if let Some(err) = &self.error_message {
            ui.colored_label(egui::Color32::RED, err);
            return;
        }

        let Some(base_tex) = self.base_texture.clone() else {
            ui.allocate_ui(egui::vec2(full_width, available_height), |ui| {
                ui.centered_and_justified(|ui| {
                    ui.label("「開く…」からTGAファイルを選択してください");
                });
            });
            return;
        };

        let (viewport_rect, response) = ui.allocate_exact_size(
            egui::vec2(full_width, available_height),
            egui::Sense::click_and_drag(),
        );

        let space_held = ui.input(|i| i.key_down(Key::Space));
        let ctrl_held = ui.input(|i| i.modifiers.ctrl);
        let zoom_combo_held = space_held && ctrl_held;

        // --- ホイールズーム(カーソル位置を中心に、毎フレームのポインタ位置に追従) ---
        let scroll = ui.input(|i| i.smooth_scroll_delta.y);
        if scroll != 0.0 {
            if let Some(hover_pos) = response.hover_pos() {
                let factor = (scroll * 0.0015).exp();
                let new_zoom = self.zoom * factor;
                self.zoom_at(hover_pos, viewport_rect.min, new_zoom);
            }
        }

        // --- Ctrl+Space+左ドラッグ(上下): ドラッグ開始位置をアンカーにズーム ---
        let is_zoom_dragging = zoom_combo_held && response.dragged_by(PointerButton::Primary);
        if is_zoom_dragging {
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

        // --- パン: 左クリックドラッグ(ズーム操作中を除く) / 中ボタンドラッグ ---
        let is_pan_dragging = (!zoom_combo_held && response.dragged_by(PointerButton::Primary))
            || response.dragged_by(PointerButton::Middle);
        if is_pan_dragging {
            self.pan += response.drag_delta();
        }

        // --- カーソルアイコン: ズーム操作中/可能なら上下矢印、パン操作中/可能なら移動マーク(IDC_SIZEALL) ---
        if response.hovered() || response.dragged() {
            let icon = if zoom_combo_held {
                egui::CursorIcon::ResizeVertical
            } else {
                egui::CursorIcon::Move
            };
            ctx.output_mut(|o| o.cursor_icon = icon);
        }

        // --- 描画 ---
        let painter = ui.painter_at(viewport_rect);

        let image_size = base_tex.size_vec2() * self.zoom;
        let image_rect = egui::Rect::from_min_size(viewport_rect.min + self.pan, image_size);

        // 白背景は画像が実際に表示される範囲(image_rect)だけに敷く
        painter.rect_filled(image_rect, 0.0, egui::Color32::WHITE);

        // 下書きレイヤーは通常のTGA画像の「下」に描画する。
        // 通常画像側の透明部分(アルファ0)から下書きが透けて見える構成。
        if self.show_draft_overlay {
            if let Some(overlay_tex) = &self.overlay_texture {
                let alpha_u8 =
                    ((self.overlay_opacity_percent as f32 / 100.0) * 255.0).round() as u8;
                let tint = egui::Color32::from_rgba_unmultiplied(255, 255, 255, alpha_u8);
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
    }
}

impl eframe::App for ViewerApp {
    // eframe 0.35 以降、App::update は App::ui に置き換えられ、
    // &egui::Context の代わりにアプリ全体を表す &mut egui::Ui が渡される。
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();

        // --- Ctrl+O でファイルを開く ---
        let open_shortcut_pressed = ctx.input(|i| i.modifiers.ctrl && i.key_pressed(Key::O));
        if open_shortcut_pressed {
            self.open_file_dialog(&ctx);
        }

        // --- 左右矢印キーでコマ送り(テキスト入力欄が無いので常時受け付けてよい) ---
        if let Some(seq) = &self.frame_sequence {
            let (pressed_left, pressed_right) = ctx.input(|i| {
                (
                    i.key_pressed(Key::ArrowLeft) || i.key_pressed(Key::Comma),
                    i.key_pressed(Key::ArrowRight) || i.key_pressed(Key::Period),
                )
            });
            if pressed_left && seq.current_index > 0 {
                self.go_to_frame(seq.current_index - 1, &ctx);
            } else if pressed_right {
                let next = if seq.current_index + 1 < seq.frames.len() {
                    seq.current_index + 1
                } else {
                    0 // 最終フレームで次へ進もうとしたら最初のフレームへループ
                };
                self.go_to_frame(next, &ctx);
            }
        }

        self.draw_toolbar(ui, &ctx);

        // 下部バー(常に1行 + 連番の場合のみシークバー本体)の高さ分を先に見積もり、
        // キャンバスの高さから差し引く(パネルを使わない構成のため、大まかな固定値で近似する)
        let has_seek_bar = self.frame_sequence.is_some();
        let seek_bar_reserved = if has_seek_bar { 68.0 } else { 38.0 };
        let canvas_height = (ui.available_height() - seek_bar_reserved).max(50.0);

        self.draw_canvas(ui, &ctx, canvas_height);

        self.draw_bottom_bar(ui, &ctx);
    }
}
