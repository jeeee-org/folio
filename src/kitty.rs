//! Kitty方式で、画像を「何桁×何行の枠に広げるか」を指定して送り、文字（placeholder）で置く。
//! `ratatui-image`のKitty方式は枠を画像の画素数から端末に決めさせるので、画素が端末の文字の
//! 大きさの倍数からずれると、端末は縦横比を保って枠に収め、上下に隙間（黒い線）が出る。
//! 枠を指定すれば、画像は元の細かさのまま送り、広げるのは端末に任せられる（送る量も減る）。
//! 仕組みは https://sw.kovidgoyal.net/kitty/graphics-protocol/#unicode-placeholders

use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result};
use image::DynamicImage;
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use ratatui::buffer::{Buffer, CellDiffOption};
use ratatui::layout::Rect;
use ratatui::style::Color;

/// 画像を置く場所を表す文字。
const PLACEHOLDER: char = '\u{10EEEE}';

/// 送って置いた画像1枚。
pub struct Placement {
    id: u32,
    rows: u16,
    /// 送る命令。最初に描く時に1回だけ出す
    transmit: String,
    sent: AtomicBool,
}

impl Placement {
    /// `image`を番号`id`で、`cols`桁×`rows`行の枠に広げて置く形にする。
    /// `tmux`ならtmuxの外の端末へ包んで送る。
    pub fn new(image: &DynamicImage, cols: u16, rows: u16, id: u32, tmux: bool) -> Result<Self> {
        let mut png = Vec::new();
        image
            .write_with_encoder(PngEncoder::new_with_quality(
                &mut png,
                CompressionType::Fast,
                FilterType::Adaptive,
            ))
            .context("画像を送る形にできません")?;
        Ok(Self {
            id,
            rows,
            transmit: transmit(&png, id, cols, rows, tmux),
            sent: AtomicBool::new(false),
        })
    }

    /// 枠の行数。
    pub fn rows(&self) -> u16 {
        self.rows
    }

    /// `area`に、画像の`skip`行目から描く（`area`の高さか画像の終わりまで）。
    pub fn render(&self, area: Rect, buf: &mut Buffer, skip: u16) {
        let [extra, r, g, b] = self.id.to_be_bytes();
        let fg = Color::Rgb(r, g, b);
        let height = area.height.min(self.rows.saturating_sub(skip));
        let mut transmit = (!self.sent.swap(true, Ordering::SeqCst)).then_some(&self.transmit);
        let mut symbol = String::new();
        for y in 0..height {
            for x in 0..area.width {
                let Some(cell) = buf.cell_mut((area.x + x, area.y + y)) else {
                    continue;
                };
                symbol.clear();
                if let Some(t) = transmit.take() {
                    symbol.push_str(t);
                }
                symbol.push(PLACEHOLDER);
                // 行の頭にだけ、行・桁・番号の上位8ビットを付ける（続く文字はそこから数える）
                if x == 0 {
                    symbol.push(diacritic(skip + y));
                    symbol.push(diacritic(0));
                    symbol.push(diacritic(u16::from(extra)));
                }
                cell.set_symbol(&symbol)
                    .set_fg(fg)
                    .set_diff_option(CellDiffOption::ForcedWidth(std::num::NonZeroU16::MIN));
            }
        }
    }
}

/// PNGを送り、`cols`桁×`rows`行の見えない置き場（文字で置く用）を作る命令。返事はさせない。
fn transmit(png: &[u8], id: u32, cols: u16, rows: u16, tmux: bool) -> String {
    let (start, esc, end) = if tmux {
        ("\x1bPtmux;", "\x1b\x1b", "\x1b\\")
    } else {
        ("", "\x1b", "")
    };
    let data = base64(png);
    let chunks: Vec<&[u8]> = data.as_bytes().chunks(4096).collect();
    let mut out = String::with_capacity(data.len() + chunks.len() * 40);
    for (i, chunk) in chunks.iter().enumerate() {
        let more = u8::from(i + 1 < chunks.len());
        out.push_str(start);
        out.push_str(esc);
        out.push_str("_Gq=2,");
        if i == 0 {
            out.push_str(&format!("i={id},a=T,U=1,f=100,t=d,c={cols},r={rows},"));
        }
        out.push_str(&format!("m={more};"));
        out.push_str(std::str::from_utf8(chunk).expect("base64は英数字"));
        out.push_str(esc);
        out.push('\\');
        out.push_str(end);
    }
    out
}

fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, &b)| n | u32::from(b) << (16 - 8 * i));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(char::from(TABLE[(n >> (18 - 6 * i) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn diacritic(n: u16) -> char {
    let code = DIACRITICS
        .get(usize::from(n))
        .copied()
        .unwrap_or(DIACRITICS[0]);
    char::from_u32(code).expect("表は正しい文字")
}

/// 行・桁の番号を表す結合文字（Kittyの`rowcolumn-diacritics.txt`の順）。
const DIACRITICS: [u32; 297] = [
    0x305, 0x30D, 0x30E, 0x310, 0x312, 0x33D, 0x33E, 0x33F, 0x346, 0x34A, 0x34B, 0x34C, 0x350,
    0x351, 0x352, 0x357, 0x35B, 0x363, 0x364, 0x365, 0x366, 0x367, 0x368, 0x369, 0x36A, 0x36B,
    0x36C, 0x36D, 0x36E, 0x36F, 0x483, 0x484, 0x485, 0x486, 0x487, 0x592, 0x593, 0x594, 0x595,
    0x597, 0x598, 0x599, 0x59C, 0x59D, 0x59E, 0x59F, 0x5A0, 0x5A1, 0x5A8, 0x5A9, 0x5AB, 0x5AC,
    0x5AF, 0x5C4, 0x610, 0x611, 0x612, 0x613, 0x614, 0x615, 0x616, 0x617, 0x657, 0x658, 0x659,
    0x65A, 0x65B, 0x65D, 0x65E, 0x6D6, 0x6D7, 0x6D8, 0x6D9, 0x6DA, 0x6DB, 0x6DC, 0x6DF, 0x6E0,
    0x6E1, 0x6E2, 0x6E4, 0x6E7, 0x6E8, 0x6EB, 0x6EC, 0x730, 0x732, 0x733, 0x735, 0x736, 0x73A,
    0x73D, 0x73F, 0x740, 0x741, 0x743, 0x745, 0x747, 0x749, 0x74A, 0x7EB, 0x7EC, 0x7ED, 0x7EE,
    0x7EF, 0x7F0, 0x7F1, 0x7F3, 0x816, 0x817, 0x818, 0x819, 0x81B, 0x81C, 0x81D, 0x81E, 0x81F,
    0x820, 0x821, 0x822, 0x823, 0x825, 0x826, 0x827, 0x829, 0x82A, 0x82B, 0x82C, 0x82D, 0x951,
    0x953, 0x954, 0xF82, 0xF83, 0xF86, 0xF87, 0x135D, 0x135E, 0x135F, 0x17DD, 0x193A, 0x1A17,
    0x1A75, 0x1A76, 0x1A77, 0x1A78, 0x1A79, 0x1A7A, 0x1A7B, 0x1A7C, 0x1B6B, 0x1B6D, 0x1B6E, 0x1B6F,
    0x1B70, 0x1B71, 0x1B72, 0x1B73, 0x1CD0, 0x1CD1, 0x1CD2, 0x1CDA, 0x1CDB, 0x1CE0, 0x1DC0, 0x1DC1,
    0x1DC3, 0x1DC4, 0x1DC5, 0x1DC6, 0x1DC7, 0x1DC8, 0x1DC9, 0x1DCB, 0x1DCC, 0x1DD1, 0x1DD2, 0x1DD3,
    0x1DD4, 0x1DD5, 0x1DD6, 0x1DD7, 0x1DD8, 0x1DD9, 0x1DDA, 0x1DDB, 0x1DDC, 0x1DDD, 0x1DDE, 0x1DDF,
    0x1DE0, 0x1DE1, 0x1DE2, 0x1DE3, 0x1DE4, 0x1DE5, 0x1DE6, 0x1DFE, 0x20D0, 0x20D1, 0x20D4, 0x20D5,
    0x20D6, 0x20D7, 0x20DB, 0x20DC, 0x20E1, 0x20E7, 0x20E9, 0x20F0, 0x2CEF, 0x2CF0, 0x2CF1, 0x2DE0,
    0x2DE1, 0x2DE2, 0x2DE3, 0x2DE4, 0x2DE5, 0x2DE6, 0x2DE7, 0x2DE8, 0x2DE9, 0x2DEA, 0x2DEB, 0x2DEC,
    0x2DED, 0x2DEE, 0x2DEF, 0x2DF0, 0x2DF1, 0x2DF2, 0x2DF3, 0x2DF4, 0x2DF5, 0x2DF6, 0x2DF7, 0x2DF8,
    0x2DF9, 0x2DFA, 0x2DFB, 0x2DFC, 0x2DFD, 0x2DFE, 0x2DFF, 0xA66F, 0xA67C, 0xA67D, 0xA6F0, 0xA6F1,
    0xA8E0, 0xA8E1, 0xA8E2, 0xA8E3, 0xA8E4, 0xA8E5, 0xA8E6, 0xA8E7, 0xA8E8, 0xA8E9, 0xA8EA, 0xA8EB,
    0xA8EC, 0xA8ED, 0xA8EE, 0xA8EF, 0xA8F0, 0xA8F1, 0xAAB0, 0xAAB2, 0xAAB3, 0xAAB7, 0xAAB8, 0xAABE,
    0xAABF, 0xAAC1, 0xFE20, 0xFE21, 0xFE22, 0xFE23, 0xFE24, 0xFE25, 0xFE26, 0x10A0F, 0x10A38,
    0x1D185, 0x1D186, 0x1D187, 0x1D188, 0x1D189, 0x1D1AA, 0x1D1AB, 0x1D1AC, 0x1D1AD, 0x1D242,
    0x1D243, 0x1D244,
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_encodes() {
        assert_eq!(base64(b"hello"), "aGVsbG8=");
        assert_eq!(base64(b"hello!"), "aGVsbG8h");
        assert_eq!(base64(b"hi"), "aGk=");
        assert_eq!(base64(b""), "");
    }

    #[test]
    fn transmit_names_the_box() {
        let t = transmit(&[0u8; 5000], 7, 120, 60, false);
        assert!(
            t.starts_with("\x1b_Gq=2,i=7,a=T,U=1,f=100,t=d,c=120,r=60,m=1;"),
            "{}",
            &t[..60]
        );
        assert!(t.ends_with("\x1b\\"));
        // 2つ目からは続きだけ。最後はm=0
        assert_eq!(t.matches("i=7").count(), 1);
        assert_eq!(t.matches("m=0;").count(), 1);
    }

    #[test]
    fn render_places_rows_from_skip() {
        let img = DynamicImage::new_rgb8(4, 4);
        let p = Placement::new(&img, 3, 5, 0x0102_0304, false).unwrap();
        let mut buf = Buffer::empty(Rect::new(0, 0, 3, 4));
        p.render(Rect::new(0, 0, 3, 4), &mut buf, 2);
        // 1回目は送る命令が先頭の文字に付く
        assert!(buf[(0, 0)].symbol().starts_with("\x1b_G"));
        let row = |y: u16| buf[(0, y)].symbol().chars().rev().nth(2).unwrap();
        assert_eq!(row(1), diacritic(3));
        // 画像は5行なので、2行目から3行だけ置く
        assert!(buf[(0, 2)].symbol().contains(PLACEHOLDER));
        assert_eq!(buf[(0, 3)].symbol(), " ");
        assert_eq!(buf[(1, 0)].fg, Color::Rgb(2, 3, 4));
        // 2回目は送らない
        let mut again = Buffer::empty(Rect::new(0, 0, 3, 4));
        p.render(Rect::new(0, 0, 3, 4), &mut again, 0);
        assert!(again[(0, 0)].symbol().starts_with(PLACEHOLDER));
    }
}
