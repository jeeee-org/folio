//! HTMLの見た目（Chromeで撮った、縦に続く1枚）を、ブラウザのようにスクロールして出す。
//! 撮った画像は縦に分かれたPNG（`chrome::segments`）。表示欄の幅に合わせて縮め、欄の高さごとの
//! 区切り（タイル）にして描き、見えている行だけを出す。位置は元の画像の画素で持つ
//! （欄の大きさが変わっても、同じところを見ていられるように）。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use image::DynamicImage;
use image::imageops::FilterType;
use ratatui::DefaultTerminal;
use ratatui::Frame;
use ratatui::crossterm::event::{
    self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEvent, MouseEventKind,
};
use ratatui::layout::{Constraint, Layout, Rect, Size};
use ratatui::style::{Color, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui_image::Resize;
use ratatui_image::sliced::{SignedPosition, SlicedImage, SlicedProtocol};
use unicode_width::UnicodeWidthStr;

use crate::graphics;
use crate::kitty;
use crate::pageview::Exit;

/// 覚えておくタイルの数。端末も送った画像を覚えていて、溜まりすぎると古いものから捨てる
/// （見えている途中の画像が消える）。なので少なめにし、捨てたタイルは端末からも消す。
const CACHE_TILES: usize = 3;
/// 読み込んでおくPNGの数。
const CACHE_SEGMENTS: usize = 3;

/// 作ったタイル。
enum Drawn {
    /// Kitty方式（枠を指定して送る）
    Kitty(kitty::Placement),
    /// ほかの描き方（欄の画素ちょうどにして`ratatui-image`で送る）
    Sliced(SlicedProtocol),
}

/// 撮ったHTMLの見た目。
pub struct WebPage {
    source: Source,
    tiles: Vec<(Tile, Result<Drawn, String>)>,
    /// 裏で先に作っているタイル
    ahead: Option<(Tile, Receiver<Result<Drawn, String>>)>,
    /// Kitty方式で送る画像の番号の元（このページで1つ）
    nonce: u32,
    /// 捨てたので端末から消す画像の番号
    forget: Vec<u32>,
}

impl Drop for WebPage {
    fn drop(&mut self) {
        let ids: Vec<u32> = self.tiles.iter().map(|(t, _)| t.id(self.nonce)).collect();
        graphics::forget_kitty_images(&ids);
    }
}

/// 撮った画像（上から順のPNG）と、読み込んだもの。
struct Source {
    /// 上から順のPNGと、その高さ（画素）
    segments: Arc<Vec<(PathBuf, u32)>>,
    /// 幅（画素）
    width: u32,
    /// 全体の高さ（画素）
    height: u32,
    decoded: Vec<(usize, DynamicImage)>,
}

/// 表示欄の幅`cols`・高さ`rows`で区切った`index`番目のタイル。`font`は作った時の1文字の大きさ（画素）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Tile {
    cols: u16,
    rows: u16,
    index: usize,
    font: (u16, u16),
}

impl Tile {
    /// Kitty方式で送る時の画像の番号（0にはしない）。
    fn id(self, nonce: u32) -> u32 {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut h = DefaultHasher::new();
        (nonce, self).hash(&mut h);
        (h.finish() as u32).max(1)
    }
}

impl WebPage {
    /// 撮った画像のフォルダを開く（大きさだけを先に読む）。
    pub fn open(dir: &Path) -> Result<Self> {
        let mut segments = Vec::new();
        let mut width = 0;
        for path in crate::chrome::segments(dir)? {
            let (w, h) = image::image_dimensions(&path)
                .with_context(|| format!("{}を読めません", path.display()))?;
            width = width.max(w);
            segments.push((path, h));
        }
        let height = segments.iter().map(|(_, h)| h).sum();
        if width == 0 || height == 0 {
            bail!("撮った画像が空です");
        }
        Ok(Self {
            source: Source {
                segments: Arc::new(segments),
                width,
                height,
                decoded: Vec::new(),
            },
            tiles: Vec::new(),
            ahead: None,
            nonce: graphics::fresh_nonce(),
            forget: Vec::new(),
        })
    }

    /// 撮った画像の高さ（画素）。
    pub fn height(&self) -> usize {
        self.source.height as usize
    }

    /// 幅`cols`桁で出した時の行数。
    pub fn rows(&self, cols: u16) -> usize {
        self.source.scale(cols).rows()
    }

    /// 元の画像の`px`画素目が、幅`cols`桁で何行目か。
    pub fn row_of(&self, px: usize, cols: u16) -> usize {
        self.source.scale(cols).row_of(px)
    }

    /// 幅`cols`桁での`row`行目が、元の画像の何画素目か。
    pub fn px_of(&self, row: usize, cols: u16) -> usize {
        self.source.scale(cols).px_of(row)
    }

    /// `area`に、上端を`top`行目にして描く。描いた後、すぐ下（無ければ上）のタイルを裏で作っておく。
    pub fn draw(&mut self, frame: &mut Frame, area: Rect, top: usize) {
        if area.width == 0 || area.height == 0 {
            return;
        }
        graphics::forget_kitty_images(&std::mem::take(&mut self.forget));
        let stride = usize::from(area.height);
        let first = top / stride;
        let count = self.rows(area.width).div_ceil(stride);
        let font = graphics::cell_pixels();
        let tile = |index| Tile {
            cols: area.width,
            rows: area.height,
            index,
            font,
        };
        // Kitty方式は1枚で画面を覆う（2画面分の高さ）。ほかは画面の高さずつ2枚を並べる
        let kitty = graphics::kitty_tmux().is_some();
        let shown = if kitty { 1 } else { 2 };
        for index in (first..first + shown).take_while(|&i| i < count) {
            let y = (index * stride) as i64 - top as i64;
            match self.tile(tile(index)) {
                Ok(Drawn::Kitty(placement)) => {
                    let skip = (-y).clamp(0, i64::from(u16::MAX)) as u16;
                    placement.render(area, frame.buffer_mut(), skip);
                }
                Ok(Drawn::Sliced(protocol)) => {
                    let position = SignedPosition {
                        x: 0,
                        y: y.clamp(-i64::from(i16::MAX), i64::from(i16::MAX)) as i16,
                    };
                    frame.render_widget(SlicedImage::new(protocol, position), area);
                }
                Err(e) => {
                    let row = area.y + y.max(0) as u16;
                    let at = Rect::new(area.x, row, area.width, 1);
                    frame.render_widget(Paragraph::new(Line::from(e.clone()).red()), at);
                }
            }
        }
        let next = [Some(first + shown), first.checked_sub(1)]
            .into_iter()
            .flatten()
            .filter(|&i| i < count)
            .map(tile)
            .find(|&t| !self.tiles.iter().any(|(c, _)| *c == t));
        if let Some(next) = next {
            self.make_ahead(next);
        }
    }

    /// `tile`を裏で作り始める（作っている途中のものがあれば、それが終わるまで待つ）。
    fn make_ahead(&mut self, tile: Tile) {
        if let Some((_, rx)) = &self.ahead {
            match rx.try_recv() {
                Err(TryRecvError::Empty) => return,
                Ok(made) => {
                    let (done, _) = self.ahead.take().expect("直前に見た");
                    self.remember(done, made);
                }
                Err(TryRecvError::Disconnected) => self.ahead = None,
            }
        }
        if self.tiles.iter().any(|(t, _)| *t == tile) {
            return;
        }
        let mut source = self.source.fresh();
        let id = tile.id(self.nonce);
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let _ = tx.send(source.make_tile(tile, id).map_err(|e| format!("{e:#}")));
        });
        self.ahead = Some((tile, rx));
    }

    fn remember(&mut self, tile: Tile, made: Result<Drawn, String>) {
        if self.tiles.len() >= CACHE_TILES {
            let (old, _) = self.tiles.remove(0);
            self.forget.push(old.id(self.nonce));
        }
        self.tiles.push((tile, made));
    }

    fn tile(&mut self, tile: Tile) -> &Result<Drawn, String> {
        // 裏で作っているのがこれなら、出来るのを待って受け取る
        if let Some((t, rx)) = &self.ahead
            && *t == tile
        {
            let made = rx
                .recv()
                .unwrap_or_else(|_| Err("タイルを作れませんでした".into()));
            self.ahead = None;
            self.remember(tile, made);
        }
        if let Some(i) = self.tiles.iter().position(|(t, _)| *t == tile) {
            let hit = self.tiles.remove(i);
            self.tiles.push(hit);
        } else {
            let made = self
                .source
                .make_tile(tile, tile.id(self.nonce))
                .map_err(|e| format!("{e:#}"));
            self.remember(tile, made);
        }
        &self.tiles.last().expect("直前に入れた").1
    }
}

impl Source {
    /// 読み込んだものを持たない写し（裏で使う）。
    fn fresh(&self) -> Self {
        Self {
            segments: Arc::clone(&self.segments),
            width: self.width,
            height: self.height,
            decoded: Vec::new(),
        }
    }

    fn scale(&self, cols: u16) -> Scale {
        self.scale_with(cols, graphics::cell_pixels())
    }

    fn scale_with(&self, cols: u16, font: (u16, u16)) -> Scale {
        Scale {
            width: self.width,
            height: self.height,
            cols,
            font: (u32::from(font.0), u32::from(font.1)),
        }
    }

    /// `id`はKitty方式で送る時の画像の番号（捨てる時に端末から消せるよう、こちらで決める）。
    fn make_tile(&mut self, tile: Tile, id: u32) -> Result<Drawn> {
        let scale = self.scale_with(tile.cols, tile.font);
        let kitty = graphics::kitty_tmux();
        // Kitty方式は2画面分、ほかは1画面分
        let span = if kitty.is_some() {
            tile.rows.saturating_mul(2)
        } else {
            tile.rows
        };
        let (y0, y1, rows) = scale.band(tile.index, tile.rows, span);
        if rows == 0 {
            bail!("ページの外です");
        }
        let image = self.crop(y0, y1)?;
        let box_w = u32::from(tile.cols) * u32::from(tile.font.0);
        let box_h = u32::from(rows) * u32::from(tile.font.1);
        if let Some(tmux) = kitty {
            // 元の細かさのまま（欄より細かければ欄の画素まで縮めて）送り、広げるのは端末に任せる。
            // 縦横比は枠と同じにする
            let w = self.width.min(box_w).max(1);
            let h = ((f64::from(w) * f64::from(box_h) / f64::from(box_w)).round() as u32).max(1);
            let image = image.resize_exact(w, h, FilterType::Triangle);
            return kitty::Placement::new(&image, tile.cols, rows, id, tmux).map(Drawn::Kitty);
        }
        let image = image.resize_exact(box_w, box_h, FilterType::Triangle);
        let size = Size::new(tile.cols, rows);
        SlicedProtocol::new_with_resize(graphics::picker(), image, size, Resize::Fit(None))
            .map(Drawn::Sliced)
            .map_err(|e| anyhow!("画像にできません: {e}"))
    }

    /// 元の画像の`y0`〜`y1`画素の帯を切り出す（PNGの境目をまたいでもよい）。
    fn crop(&mut self, y0: u32, y1: u32) -> Result<DynamicImage> {
        let mut out = image::RgbaImage::new(self.width, y1 - y0);
        let mut top = 0;
        for i in 0..self.segments.len() {
            let h = self.segments[i].1;
            let (from, to) = (y0.max(top), y1.min(top + h));
            if from < to {
                let seg = self.segment(i)?;
                let part = seg
                    .crop_imm(0, from - top, seg.width(), to - from)
                    .to_rgba8();
                image::imageops::replace(&mut out, &part, 0, i64::from(from - y0));
            }
            top += h;
            if top >= y1 {
                break;
            }
        }
        Ok(DynamicImage::ImageRgba8(out))
    }

    fn segment(&mut self, i: usize) -> Result<&DynamicImage> {
        if let Some(at) = self.decoded.iter().position(|(n, _)| *n == i) {
            let hit = self.decoded.remove(at);
            self.decoded.push(hit);
        } else {
            let path = &self.segments[i].0;
            let image =
                image::open(path).with_context(|| format!("{}を読めません", path.display()))?;
            if self.decoded.len() >= CACHE_SEGMENTS {
                self.decoded.remove(0);
            }
            self.decoded.push((i, image));
        }
        Ok(&self.decoded.last().expect("直前に入れた").1)
    }
}

/// 元の画像（`width`×`height`画素）を、幅`cols`桁（文字は`font`画素）に縮めて出す時の換算。
#[derive(Debug, Clone, Copy)]
struct Scale {
    width: u32,
    height: u32,
    cols: u16,
    font: (u32, u32),
}

impl Scale {
    /// 1行が元の画像の何画素か。
    fn px_per_row(self) -> f64 {
        let out_w = f64::from(u32::from(self.cols).max(1) * self.font.0.max(1));
        f64::from(self.font.1.max(1)) * f64::from(self.width) / out_w
    }

    fn rows(self) -> usize {
        (f64::from(self.height) / self.px_per_row()).ceil() as usize
    }

    fn row_of(self, px: usize) -> usize {
        (px as f64 / self.px_per_row()).round() as usize
    }

    fn px_of(self, row: usize) -> usize {
        (row as f64 * self.px_per_row()).floor() as usize
    }

    /// `index`番目のタイル（`stride`行ごとに始まり、`span`行の高さ）の、元の画像の帯（`y0`〜`y1`）と行数。
    /// ページの終わりにかかるタイルは短い。ページの外なら行数は0。
    fn band(self, index: usize, stride: u16, span: u16) -> (u32, u32, u16) {
        let ppr = self.px_per_row();
        let first = index * usize::from(stride);
        let here = (self.rows().saturating_sub(first)).min(usize::from(span));
        if here == 0 {
            return (0, 0, 0);
        }
        let y0 = ((first as f64 * ppr).round() as u32).min(self.height - 1);
        let y1 = (((first + here) as f64 * ppr).round() as u32).clamp(y0 + 1, self.height);
        (y0, y1, here as u16)
    }
}

/// 打ちかけのキー（`gg`の1打目と、`5j`のような回数）。
#[derive(Debug, Default)]
struct Keys {
    pending_g: bool,
    count: Option<usize>,
}

/// キーで決まる動き。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    /// 行で動く
    Rows(isize),
    /// 画面の高さの何分の何で動く（`(向き, 半分か)`）
    Screen(isize, bool),
    Top,
    Bottom,
}

impl Keys {
    fn action(&mut self, key: KeyEvent) -> Option<Result<Step, Exit>> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let pending_g = std::mem::take(&mut self.pending_g);
        if let KeyCode::Char(c @ '0'..='9') = key.code
            && !(c == '0' && self.count.is_none())
        {
            let d = c as usize - '0' as usize;
            self.count = Some(self.count.unwrap_or(0).saturating_mul(10).saturating_add(d));
            return None;
        }
        let n = self.count.take().unwrap_or(1) as isize;
        Some(Ok(match key.code {
            KeyCode::Char('g') if pending_g => Step::Top,
            KeyCode::Char('g') => {
                self.pending_g = true;
                return None;
            }
            KeyCode::Char('c') if ctrl => return Some(Err(Exit::Quit)),
            KeyCode::Char('e') if ctrl => Step::Rows(n),
            KeyCode::Char('y') if ctrl => Step::Rows(-n),
            KeyCode::Char('d') if ctrl => Step::Screen(1, true),
            KeyCode::Char('u') if ctrl => Step::Screen(-1, true),
            KeyCode::Char('f') if ctrl => Step::Screen(1, false),
            KeyCode::Char('b') if ctrl => Step::Screen(-1, false),
            KeyCode::Char('j') | KeyCode::Down | KeyCode::Enter => Step::Rows(n),
            KeyCode::Char('k') | KeyCode::Up => Step::Rows(-n),
            KeyCode::Char('d') => Step::Screen(1, true),
            KeyCode::Char('u') => Step::Screen(-1, true),
            KeyCode::Char(' ' | 'f') | KeyCode::PageDown => Step::Screen(1, false),
            KeyCode::Char('b') | KeyCode::PageUp => Step::Screen(-1, false),
            KeyCode::Home => Step::Top,
            KeyCode::Char('G') | KeyCode::End => Step::Bottom,
            KeyCode::Char('i') => return Some(Err(Exit::ToText)),
            KeyCode::Char('e') => return Some(Err(Exit::Edit)),
            KeyCode::Char('+' | '=') => return Some(Err(Exit::Zoom(1))),
            KeyCode::Char('-') => return Some(Err(Exit::Zoom(-1))),
            KeyCode::Char('0') => return Some(Err(Exit::Zoom(0))),
            KeyCode::Char('q') | KeyCode::Esc => return Some(Err(Exit::Quit)),
            _ => return None,
        }))
    }
}

/// 動いた後の上端の行。`total`行のうち、高さ`height`行の画面に収まる範囲にする。
fn stepped(top: usize, step: Step, height: usize, total: usize) -> usize {
    let last = total.saturating_sub(height);
    let next = match step {
        Step::Rows(d) => top.saturating_add_signed(d),
        Step::Screen(sign, half) => {
            let by = if half {
                (height / 2).max(1)
            } else {
                height.saturating_sub(2).max(1)
            };
            top.saturating_add_signed(sign * by as isize)
        }
        Step::Top => 0,
        Step::Bottom => last,
    };
    next.min(last)
}

/// 全画面で動かす。`top`は上端の位置（元の画像の画素）で、閉じた時の位置が入って返る。
/// `notice`は最初にステータス行へ出す知らせ。
pub fn run(
    terminal: &mut DefaultTerminal,
    page: &mut WebPage,
    name: &str,
    top: &mut usize,
    notice: Option<String>,
) -> Result<Exit> {
    let mut keys = Keys::default();
    let mut message = notice;
    let mut dirty = true;
    loop {
        let screen: Rect = terminal.size()?.into();
        let body = body_area(screen);
        let total = page.rows(body.width);
        let height = usize::from(body.height);
        let mut row = page
            .row_of(*top, body.width)
            .min(total.saturating_sub(height));
        if dirty {
            terminal.draw(|f| {
                page.draw(f, body, row);
                draw_status(f, name, row, height, total, message.as_deref());
            })?;
        }
        dirty = true;
        // 溜まった入力（ホイールを回し続けた時など）はまとめて動かしてから描く
        let mut moved = false;
        let mut ev = event::read()?;
        loop {
            match ev {
                Event::Key(key) if key.kind == KeyEventKind::Press => {
                    message = None;
                    match keys.action(key) {
                        Some(Ok(step)) => {
                            row = stepped(row, step, height, total);
                            moved = true;
                        }
                        Some(Err(exit)) => {
                            *top = page.px_of(row, body.width);
                            return Ok(exit);
                        }
                        None => {}
                    }
                }
                Event::Mouse(MouseEvent { kind, .. }) => {
                    let d = match kind {
                        MouseEventKind::ScrollDown => crate::viewer::WHEEL_STEP,
                        MouseEventKind::ScrollUp => -crate::viewer::WHEEL_STEP,
                        _ => 0,
                    };
                    if d != 0 {
                        row = stepped(row, Step::Rows(d), height, total);
                        moved = true;
                    } else if !moved {
                        dirty = false;
                    }
                }
                Event::Resize(..) => dirty = true,
                _ => {}
            }
            if !event::poll(Duration::ZERO)? {
                break;
            }
            ev = event::read()?;
        }
        if moved {
            *top = page.px_of(row, body.width);
            dirty = true;
        }
    }
}

/// 画面のうち、絵を描く場所（下の1行はステータス行）。
fn body_area(screen: Rect) -> Rect {
    let [body, _] = Layout::vertical([Constraint::Fill(1), Constraint::Length(1)]).areas(screen);
    body
}

fn draw_status(
    frame: &mut Frame,
    name: &str,
    top: usize,
    height: usize,
    total: usize,
    message: Option<&str>,
) {
    let [_, status] =
        Layout::vertical([Constraint::Fill(1), Constraint::Length(1)]).areas(frame.area());
    let left = match message {
        Some(m) => format!(" {m}"),
        None => {
            let zoom = crate::convert::html_zoom();
            let zoom = if zoom == 100 {
                String::new()
            } else {
                format!("  拡大{zoom}%")
            };
            format!(
                " {name}  {}{zoom}  {}",
                position(top, height, total),
                graphics::protocol_name()
            )
        }
    };
    let right =
        "j/k:スクロール  Space/b:1画面  gg/G:先頭/末尾  +/-:拡大縮小  i:ソース  e:編集  q:終了 ";
    let gap = (status.width as usize).saturating_sub(left.width() + right.width());
    let line = Line::from(vec![
        Span::raw(left),
        Span::raw(" ".repeat(gap)),
        Span::raw(right).dim(),
    ]);
    frame.render_widget(
        Paragraph::new(line).style(Style::new().bg(Color::Indexed(238)).fg(Color::White)),
        status,
    );
}

/// 見えている行の範囲と、どこまで読んだか（%）。
pub fn position(top: usize, height: usize, total: usize) -> String {
    let end = (top + height).min(total);
    let percent = if total <= height {
        100
    } else {
        end * 100 / total.max(1)
    };
    format!("{}〜{end} / {total}行（{percent}%）", top + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scale(cols: u16) -> Scale {
        // 幅2560・高さ10000画素を、文字10×20画素の端末に出す
        Scale {
            width: 2560,
            height: 10000,
            cols,
            font: (10, 20),
        }
    }

    #[test]
    fn rows_follow_the_width() {
        // 256桁なら等倍（1行20画素）、128桁なら半分（1行40画素）
        assert_eq!(scale(256).rows(), 500);
        assert_eq!(scale(128).rows(), 250);
        // 行と画素は行き来しても同じ行に戻る
        for row in [0, 1, 37, 249] {
            let s = scale(128);
            assert_eq!(s.row_of(s.px_of(row)), row);
        }
    }

    #[test]
    fn bands_cover_the_image_without_gaps() {
        let s = scale(100);
        let rows = 30;
        let (mut covered, mut index) = (0, 0);
        loop {
            let (y0, y1, here) = s.band(index, rows, rows);
            if here == 0 {
                break;
            }
            // 隣のタイルとちょうどつながる
            assert_eq!(y0, covered, "{index}");
            covered = y1;
            index += 1;
        }
        assert_eq!(covered, 10000);
        assert_eq!(index, s.rows().div_ceil(usize::from(rows)));
        // 2画面分の高さのタイルは、次のタイルの終わりまで届く
        assert_eq!(s.band(0, rows, rows * 2).1, s.band(1, rows, rows).1);
    }

    #[test]
    fn steps_stay_on_the_page() {
        assert_eq!(stepped(0, Step::Rows(-3), 10, 100), 0);
        assert_eq!(stepped(85, Step::Rows(10), 10, 100), 90);
        assert_eq!(stepped(0, Step::Screen(1, false), 10, 100), 8);
        assert_eq!(stepped(20, Step::Screen(-1, true), 10, 100), 15);
        assert_eq!(stepped(3, Step::Bottom, 10, 100), 90);
        assert_eq!(stepped(3, Step::Bottom, 10, 5), 0);
    }

    #[test]
    fn keys_scroll_and_exit() {
        let mut k = Keys::default();
        let press = |k: &mut Keys, c| k.action(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        assert_eq!(press(&mut k, 'j'), Some(Ok(Step::Rows(1))));
        assert_eq!(press(&mut k, '5'), None);
        assert_eq!(press(&mut k, 'k'), Some(Ok(Step::Rows(-5))));
        assert_eq!(press(&mut k, 'g'), None);
        assert_eq!(press(&mut k, 'g'), Some(Ok(Step::Top)));
        assert_eq!(press(&mut k, 'G'), Some(Ok(Step::Bottom)));
        assert_eq!(press(&mut k, ' '), Some(Ok(Step::Screen(1, false))));
        assert_eq!(press(&mut k, 'i'), Some(Err(Exit::ToText)));
        assert_eq!(press(&mut k, 'e'), Some(Err(Exit::Edit)));
        assert_eq!(press(&mut k, '+'), Some(Err(Exit::Zoom(1))));
        assert_eq!(press(&mut k, '-'), Some(Err(Exit::Zoom(-1))));
        assert_eq!(press(&mut k, '0'), Some(Err(Exit::Zoom(0))));
        // 回数の途中の0は回数
        assert_eq!(press(&mut k, '1'), None);
        assert_eq!(press(&mut k, '0'), None);
        assert_eq!(press(&mut k, 'j'), Some(Ok(Step::Rows(10))));
        assert_eq!(press(&mut k, 'q'), Some(Err(Exit::Quit)));
    }

    #[test]
    fn position_shows_range_and_percent() {
        assert_eq!(position(0, 10, 100), "1〜10 / 100行（10%）");
        assert_eq!(position(90, 10, 100), "91〜100 / 100行（100%）");
        assert_eq!(position(0, 10, 4), "1〜4 / 4行（100%）");
    }
}
