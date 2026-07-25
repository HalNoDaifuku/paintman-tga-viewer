//! TGAファイルのパーサー。
//!
//! 標準的なTGA画像デコードに加え、RETAS PaintMan独自の
//! 「下書きレイヤー」隠しデータ（通常のTGAビューアやCLIP STUDIO自身でも
//! 見えない、ファイル末尾に追記された1bit/pixelマスクデータ）を検出・
//! デコードする機能を持つ。
//!
//! # 隠しデータのフォーマット概要
//!
//! ```text
//! [標準TGAヘッダー(18B)] [メイン画像RLEデータ]
//! [フッター1: "TRUEVISION-XFILE.\0" (偽の終端に見える)]
//! [64x48 サムネイル画像(TGA形式)]
//! [フッター2: "TRUEVISION-XFILE.\0"]
//! [★下書きレイヤーブロック★ (存在する場合のみ。tag=0xFF060000で始まる)]
//! [RETASマーカー + 固定長メタデータ]
//! [最終フッター]
//! ```
//!
//! 下書きレイヤーブロックの内部構造：
//!
//! ```text
//! アウターヘッダー(28B、各フィールドは「16bit値+16bitパディング0」の4byteスロット):
//!   tag: u16      (0xFF06固定)
//!   headerLen: u16 (=24)
//!   tileCount: u16 (タイル数、これが0なら下書きレイヤーなし)
//!   tileCount2: u16 (同じ値の重複)
//!   reserved: u16 (=0)
//!   canvasWidth: u16
//!   canvasHeight: u16
//!
//! タイルレコード × tileCount 個 (連続配置):
//!   bpp: u32 (表示用。実データは常に1bit/pixel)
//!   x, y: u32, u32       (キャンバス上の左上座標)
//!   w, h: u32, u32       (領域の幅・高さ)
//!   widthBytes: u32      (= ceil(w / 8)。1行のバイト数)
//!   unk1: u16, flags: u16, unk2: u16
//!   dataLen: u16         (直後に続くRLEデータのバイト長)
//!   RLEデータ: dataLen バイト
//!     -> widthBytes * h バイトにデコードすると、1bit/pixelのビットマップ
//!        (ビット=0: ストロークあり, ビット=1: 背景) が得られる。
//!
//! 注意: 実測により、1個目のタイル(tile0)のbpp/x/y/w/h/widthBytesは
//! 「値+ゼロパディング」形式で格納されているが、2個目以降のタイルは
//! 素直な32bit値として格納されていることが確認されている。
//! 本パーサーはどちらの形式にも対応できるよう、まずパディング形式を試し、
//! パディングが0でなければプレーンな32bit値として解釈する。
//! ```

use std::fmt;

pub const TGA_FOOTER_SIGNATURE: &[u8] = b"TRUEVISION-XFILE";
const DRAFT_TAG: u16 = 0xFF06;

/// `image` クレートで正確にデコードを試みる。
/// PaintMan隠しレイヤーの有無に関わらず、通常の可視画像はTGA仕様に
/// 準拠しているため、専用ライブラリでのデコードが可能。
/// 失敗した場合は None を返し、呼び出し側で自前デコーダにフォールバックする。
fn decode_with_image_crate(data: &[u8]) -> Option<DecodedImage> {
    let img = image::load_from_memory_with_format(data, image::ImageFormat::Tga).ok()?;
    let rgba_img = img.to_rgba8();
    let (width, height) = (rgba_img.width(), rgba_img.height());
    Some(DecodedImage {
        width,
        height,
        rgba: rgba_img.into_raw(),
    })
}

#[derive(Debug)]
#[allow(dead_code)] // Other は将来のエラー種別追加に備えて用意している汎用バリアント
pub enum TgaError {
    TooShort,
    UnsupportedImageType(u8),
    UnsupportedBpp(u8),
    RleOverrun,
    Other(String),
}

impl fmt::Display for TgaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TgaError::TooShort => write!(f, "ファイルが短すぎます"),
            TgaError::UnsupportedImageType(t) => write!(f, "未対応の画像タイプです: {t}"),
            TgaError::UnsupportedBpp(b) => write!(f, "未対応のビット深度です: {b}bpp"),
            TgaError::RleOverrun => write!(f, "RLEデコード中にデータ末尾を超えました"),
            TgaError::Other(s) => write!(f, "{s}"),
        }
    }
}

impl std::error::Error for TgaError {}

/// デコード済みのメイン画像（RGBA8, 上から下、左から右の順で格納）
pub struct DecodedImage {
    pub width: u32,
    pub height: u32,
    /// RGBA8、長さ = width*height*4
    pub rgba: Vec<u8>,
}

/// 下書きレイヤーの1タイル（ストローク領域）
pub struct DraftTile {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
    /// 1行あたりのバイト数 (= ceil(w/8))
    pub width_bytes: u32,
    /// widthBytes * h バイトの1bit/pixelビットマップ (ビット0=ストローク)
    pub bitmap: Vec<u8>,
    /// このタイル(ストローク)のペン色 (R, G, B)。
    ///
    /// 実データの検証により判明した式:
    ///   R = flags の下位1byte
    ///   G = flags の上位1byte
    ///   B = unk1  の下位1byte
    /// (unk1 の上位1byteは常に0xFFで、色情報ではない固定マーカーと思われる)
    pub color: (u8, u8, u8),
}

impl DraftTile {
    /// (px, py) がストローク位置かどうか。(px, py) はタイルローカル座標。
    pub fn is_stroke_at(&self, local_x: u32, local_y: u32) -> bool {
        if local_x >= self.w || local_y >= self.h {
            return false;
        }
        let byte_idx = (local_y * self.width_bytes + local_x / 8) as usize;
        let bit_idx = 7 - (local_x % 8); // MSBファースト
        match self.bitmap.get(byte_idx) {
            Some(byte) => (byte >> bit_idx) & 1 == 0, // ビット0 = ストローク
            None => false,
        }
    }
}

/// 下書きレイヤー全体（複数タイルの集合）
pub struct DraftLayer {
    // 現状アプリ側では未参照だが、仕様上の意味を持つ値なので保持している
    // (アウターヘッダーに含まれるキャンバスサイズ。本来メイン画像と一致するはず)
    #[allow(dead_code)]
    pub canvas_width: u32,
    #[allow(dead_code)]
    pub canvas_height: u32,
    pub tiles: Vec<DraftTile>,
}

pub struct ParsedTga {
    pub image: DecodedImage,
    /// PaintMan向け出力かつ下書きレイヤーが存在する場合のみ Some
    pub draft_layer: Option<DraftLayer>,
}

/// TGAファイル全体（バイト列）をパースする。
pub fn parse_tga(data: &[u8]) -> Result<ParsedTga, TgaError> {
    if data.len() < 18 {
        return Err(TgaError::TooShort);
    }

    // 自前デコーダは「隠しレイヤーを探すためのメイン画像終端オフセット」を
    // 得る目的で必ず実行する（下書きレイヤー検出に必須）。
    let (fallback_image, main_image_end) = decode_main_image(data, 0)?;

    // 表示用の画像そのものは、可能な限り `image` クレートで
    // 正確にデコードしたものを優先して使う。失敗時のみ自前デコード結果を使う。
    let image = decode_with_image_crate(data).unwrap_or(fallback_image);

    let draft_layer = detect_and_parse_draft_layer(data, main_image_end);

    Ok(ParsedTga { image, draft_layer })
}

/// TGAヘッダーを読み、指定オフセットから1枚分の画像をRGBA8にデコードする。
/// 戻り値は (画像, デコード終了後のバイトオフセット)。
/// メイン画像・サムネイルの両方のデコードに使う共通ルーチン。
fn decode_main_image(data: &[u8], header_offset: usize) -> Result<(DecodedImage, usize), TgaError> {
    if data.len() < header_offset + 18 {
        return Err(TgaError::TooShort);
    }
    let header = &data[header_offset..header_offset + 18];
    let id_len = header[0] as usize;
    let image_type = header[2];
    let width = u16::from_le_bytes([header[12], header[13]]) as u32;
    let height = u16::from_le_bytes([header[14], header[15]]) as u32;
    let bpp = header[16];
    let descriptor = header[17];
    let top_to_bottom = (descriptor & 0x20) != 0; // bit5: 1ならtop-left origin

    if bpp != 24 && bpp != 32 {
        return Err(TgaError::UnsupportedBpp(bpp));
    }
    let bytes_per_pixel = (bpp / 8) as usize;

    let pixel_data_start = header_offset + 18 + id_len;
    let needed_pixels = (width as usize) * (height as usize);

    let mut raw = vec![0u8; needed_pixels * bytes_per_pixel];

    let end_offset = match image_type {
        2 => {
            // 無圧縮
            let total_bytes = needed_pixels * bytes_per_pixel;
            let end = pixel_data_start + total_bytes;
            if data.len() < end {
                return Err(TgaError::RleOverrun);
            }
            raw.copy_from_slice(&data[pixel_data_start..end]);
            end
        }
        10 => {
            // RLE圧縮 (PackBits系)
            let mut pos = pixel_data_start;
            let mut pixel_count = 0usize;
            let mut out_pos = 0usize;
            while pixel_count < needed_pixels {
                if pos >= data.len() {
                    return Err(TgaError::RleOverrun);
                }
                let packet_header = data[pos];
                pos += 1;
                let count = ((packet_header & 0x7f) + 1) as usize;
                if packet_header & 0x80 != 0 {
                    // RLEパケット: 1ピクセル分の値がcount回繰り返される
                    if pos + bytes_per_pixel > data.len() {
                        return Err(TgaError::RleOverrun);
                    }
                    let px = &data[pos..pos + bytes_per_pixel];
                    for _ in 0..count {
                        raw[out_pos..out_pos + bytes_per_pixel].copy_from_slice(px);
                        out_pos += bytes_per_pixel;
                    }
                    pos += bytes_per_pixel;
                } else {
                    // RAWパケット: count個の生ピクセル値が続く
                    let n = count * bytes_per_pixel;
                    if pos + n > data.len() {
                        return Err(TgaError::RleOverrun);
                    }
                    raw[out_pos..out_pos + n].copy_from_slice(&data[pos..pos + n]);
                    out_pos += n;
                    pos += n;
                }
                pixel_count += count;
            }
            pos
        }
        t => return Err(TgaError::UnsupportedImageType(t)),
    };

    // BGR(A) -> RGBA へ変換。TGAは既定でBGR(A)順。
    let mut rgba = vec![0u8; needed_pixels * 4];
    for i in 0..needed_pixels {
        let s = i * bytes_per_pixel;
        let d = i * 4;
        let b = raw[s];
        let g = raw[s + 1];
        let r = raw[s + 2];
        let a = if bytes_per_pixel == 4 { raw[s + 3] } else { 255 };
        rgba[d] = r;
        rgba[d + 1] = g;
        rgba[d + 2] = b;
        rgba[d + 3] = a;
    }

    // TGAはデフォルトでbottom-left origin。top-leftでなければ縦反転する。
    if !top_to_bottom {
        flip_vertical(&mut rgba, width as usize, height as usize);
    }

    Ok((
        DecodedImage {
            width,
            height,
            rgba,
        },
        end_offset,
    ))
}

fn flip_vertical(rgba: &mut [u8], width: usize, height: usize) {
    let row_bytes = width * 4;
    let mut tmp = vec![0u8; row_bytes];
    for y in 0..height / 2 {
        let top = y * row_bytes;
        let bottom = (height - 1 - y) * row_bytes;
        tmp.copy_from_slice(&rgba[top..top + row_bytes]);
        rgba.copy_within(bottom..bottom + row_bytes, top);
        rgba[bottom..bottom + row_bytes].copy_from_slice(&tmp);
    }
}

/// メイン画像デコード後の位置から、PaintMan隠しデータ構造を検出してパースする。
/// 見つからない、または解析に失敗した場合は None を返す（エラーにはしない。
/// 通常出力ファイルや、下書きレイヤーを含まないファイルではこれが普通）。
fn detect_and_parse_draft_layer(data: &[u8], main_image_end: usize) -> Option<DraftLayer> {
    // フッター1（メイン画像の直後にある偽の終端マーカー）を探す
    let footer1 = find_bytes(data, TGA_FOOTER_SIGNATURE, main_image_end)?;

    // サムネイル画像のヘッダーは footer1 + 18(署名+NUL) + 2(不明バイト) の位置
    let thumb_header_offset = footer1 + 18 + 2;
    let (_thumb_image, thumb_end) = decode_main_image(data, thumb_header_offset).ok()?;

    // フッター2（サムネイルの直後の、2つ目の偽の終端マーカー）を探す
    let footer2 = find_bytes(data, TGA_FOOTER_SIGNATURE, thumb_end)?;
    let after_footer2 = footer2 + 18 + 2;

    // "RETAS" マーカーを探す。footer2とRETASの間には、下書きレイヤーの
    // 有無にかかわらず常に存在する別の(未解析の)メタデータ領域があるため、
    // 下書きレイヤーのタグ(0xFF060000)は直後ではなくこの範囲のどこかにある。
    let retas_pos = find_bytes(data, b"RETAS", after_footer2)?;
    if retas_pos <= after_footer2 {
        return None;
    }

    // タグ(0xFF060000)はファイルによっては複数回出現することがある。
    // 例: 1つ目が「タイル数0の別種の空ブロック」(len=192など、24以外)で、
    // 2つ目が実際のタイルを持つ本物の下書きレイヤーブロック、というケースを確認済み。
    // 最初に見つかったタグの解析結果(タイル数0)だけで諦めず、後続のタグも
    // 順番に試し、実際にタイルを含むブロックが見つかればそれを採用する。
    let tag_bytes = [0xFFu8, 0x06, 0x00, 0x00];
    let mut search_from = after_footer2;
    while let Some(tag_pos) = find_bytes(&data[..retas_pos], &tag_bytes, search_from) {
        let block = &data[tag_pos..retas_pos];
        if let Some(draft) = parse_draft_block(block) {
            return Some(draft);
        }
        // このタグ位置では有効な下書きレイヤーが得られなかったので、
        // 次のタグ出現位置から再度探す
        search_from = tag_pos + tag_bytes.len();
    }

    None
}

fn find_bytes(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if from >= haystack.len() || needle.is_empty() {
        return None;
    }
    haystack[from..]
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|p| p + from)
}

/// 下書きレイヤーブロックの中身をパースする。
fn parse_draft_block(block: &[u8]) -> Option<DraftLayer> {
    // アウターヘッダー: 7フィールド x 4byte(値2byte+パディング2byte) = 28byte
    let mut p = 0usize;
    let tag = read_padded_u16(block, p)?;
    p += 4;
    if tag != DRAFT_TAG {
        return None;
    }
    let _header_len = read_padded_u16(block, p)?;
    p += 4;
    let tile_count = read_padded_u16(block, p)? as usize;
    p += 4;
    let _tile_count2 = read_padded_u16(block, p)?;
    p += 4;
    let _reserved = read_padded_u16(block, p)?;
    p += 4;
    let canvas_width = read_padded_u16(block, p)? as u32;
    p += 4;
    let canvas_height = read_padded_u16(block, p)? as u32;
    p += 4;

    if tile_count == 0 {
        // タグはあるがタイル数0 = 下書きストロークなし
        return None;
    }

    let mut tiles = Vec::with_capacity(tile_count);

    for _ in 0..tile_count {
        let (bpp_x_y_w_h_wb, next_p) = read_tile_geometry(block, p)?;
        let (_bpp, x, y, w, h, width_bytes) = bpp_x_y_w_h_wb;
        p = next_p;

        // タイトな2byteフィールド x4 (unk1, flags, unk2, dataLen)
        if p + 8 > block.len() {
            return None;
        }
        let unk1 = read_u16_be(block, p);
        let flags = read_u16_be(block, p + 2);
        let _unk2 = read_u16_be(block, p + 4);
        let data_len = read_u16_be(block, p + 6) as usize;
        p += 8;

        if p + data_len > block.len() {
            return None;
        }
        let rle_data = &block[p..p + data_len];
        p += data_len;

        let needed = (width_bytes as usize) * (h as usize);
        let bitmap = decode_rle_bytes(rle_data, needed)?;

        // ペン色の復元 (実データ検証済みの式):
        //   R = flagsの下位1byte, G = flagsの上位1byte, B = unk1の下位1byte
        let color = (
            (flags & 0x00ff) as u8,
            (flags >> 8) as u8,
            (unk1 & 0x00ff) as u8,
        );

        tiles.push(DraftTile {
            x,
            y,
            w,
            h,
            width_bytes,
            bitmap,
            color,
        });
    }

    Some(DraftLayer {
        canvas_width,
        canvas_height,
        tiles,
    })
}

/// タイルの bpp,x,y,w,h,widthBytes (6フィールド) を読む。
///
/// 実データの検証により、2種類の異なるエンコード方式が混在することが
/// 判明している:
///
/// - モードA (tile0で観測): bpp,x,y,w,h の5フィールドは
///   「値(u16, 先頭2byte) + ゼロパディング(u16, 後続2byte)」の4byteスロット。
///   ただし直後の widthBytes だけは特殊で、パディング無しの
///   タイトな2byteフィールドになっている（すぐ後に続く unk1 等と同じ並び）。
/// - モードB (tile1以降で観測): bpp,x,y,w,h,widthBytes の6フィールド
///   すべてが素直な32bit BE値（パディングなし、4byteずつ）。
///
/// 判定方法: まずモードAとしてbpp,x,y,w,hの5フィールド分のパディングが
/// すべて0かをチェックする。5つとも0ならモードA（widthBytesはタイト2byte
/// として読む）。1つでも非0ならモードBとして6フィールドとも
/// プレーンな32bit BE値で読み直す。
///
/// 戻り値: ((bpp,x,y,w,h,widthBytes), 読み取り後の位置)
fn read_tile_geometry(
    block: &[u8],
    p: usize,
) -> Option<((u32, u32, u32, u32, u32, u32), usize)> {
    // モードA: bpp,x,y,w,h (5フィールド, 20byte) が「値+ゼロパディング」形式か試す
    if p + 20 <= block.len() {
        let mut vals = [0u32; 5];
        let mut padded_ok = true;
        for (i, slot) in vals.iter_mut().enumerate() {
            let off = p + i * 4;
            let v = read_u16_be(block, off);
            let pad = read_u16_be(block, off + 2);
            if pad != 0 {
                padded_ok = false;
                break;
            }
            *slot = v as u32;
        }
        if padded_ok {
            // widthBytes はパディング無しのタイトな2byteフィールド
            let wb_off = p + 20;
            if wb_off + 2 > block.len() {
                return None;
            }
            let width_bytes = read_u16_be(block, wb_off) as u32;
            let [bpp, x, y, w, h] = vals;
            return Some(((bpp, x, y, w, h, width_bytes), wb_off + 2));
        }
    }

    // モードB: bpp,x,y,w,h,widthBytes の6フィールドすべてプレーンな32bit BE
    if p + 24 > block.len() {
        return None;
    }
    let bpp = read_u32_be(block, p);
    let x = read_u32_be(block, p + 4);
    let y = read_u32_be(block, p + 8);
    let w = read_u32_be(block, p + 12);
    let h = read_u32_be(block, p + 16);
    let width_bytes = read_u32_be(block, p + 20);
    Some(((bpp, x, y, w, h, width_bytes), p + 24))
}

fn read_padded_u16(block: &[u8], p: usize) -> Option<u16> {
    if p + 4 > block.len() {
        return None;
    }
    let v = read_u16_be(block, p);
    let pad = read_u16_be(block, p + 2);
    if pad != 0 {
        return None;
    }
    Some(v)
}

fn read_u16_be(data: &[u8], p: usize) -> u16 {
    u16::from_be_bytes([data[p], data[p + 1]])
}

fn read_u32_be(data: &[u8], p: usize) -> u32 {
    u32::from_be_bytes([data[p], data[p + 1], data[p + 2], data[p + 3]])
}

/// PaintMan下書きレイヤーのRLE(PackBits系、バイト単位)をデコードする。
/// `needed` バイトちょうどに達したら終了する。
fn decode_rle_bytes(data: &[u8], needed: usize) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(needed);
    let mut pos = 0usize;
    while out.len() < needed {
        if pos >= data.len() {
            return None;
        }
        let packet_header = data[pos];
        pos += 1;
        let count = ((packet_header & 0x7f) + 1) as usize;
        if packet_header & 0x80 != 0 {
            if pos >= data.len() {
                return None;
            }
            let val = data[pos];
            pos += 1;
            for _ in 0..count {
                out.push(val);
            }
        } else {
            if pos + count > data.len() {
                return None;
            }
            out.extend_from_slice(&data[pos..pos + count]);
            pos += count;
        }
    }
    out.truncate(needed);
    Some(out)
}
