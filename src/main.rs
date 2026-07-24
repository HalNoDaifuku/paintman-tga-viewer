// Windowsでexeを実行した際に、背後に黒いコンソールウィンドウが
// 表示されないようにする(Windows以外では無視される)。
#![windows_subsystem = "windows"]

mod app;
mod tga;

use eframe::egui;

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_inner_size([1100.0, 750.0]),
        ..Default::default()
    };

    eframe::run_native(
        "PaintMan TGA Viewer",
        options,
        Box::new(|cc| {
            setup_japanese_font(&cc.egui_ctx);
            Ok(Box::new(app::ViewerApp::default()))
        }),
    )
}

/// 日本語フォント(Noto Sans JP)をeguiに登録する。
/// `assets/fonts/NotoSansJP-VariableFont_wght.ttf` をバイナリに埋め込む。
fn setup_japanese_font(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();

    fonts.font_data.insert(
        "noto_sans_jp".to_owned(),
        // egui 0.35 では FontData を Arc で保持するため .into() で変換する
        egui::FontData::from_static(include_bytes!(
            "../assets/fonts/NotoSansJP-VariableFont_wght.ttf"
        ))
        .into(),
    );

    // Proportional(可変幅)フォントの最優先に日本語フォントを挿入
    fonts
        .families
        .entry(egui::FontFamily::Proportional)
        .or_default()
        .insert(0, "noto_sans_jp".to_owned());

    // Monospace(等幅)でも日本語が出せるよう、フォールバックとして追加
    fonts
        .families
        .entry(egui::FontFamily::Monospace)
        .or_default()
        .push("noto_sans_jp".to_owned());

    ctx.set_fonts(fonts);
}
