//! 画面なしのChromeを、開発者ツールの約束事（Chrome DevTools Protocol）でパイプ越しに動かし、
//! HTMLをブラウザの画面の見た目のまま、縦に続く1枚として撮る。
//! 印刷（PDF）では紙の幅で組み直され、印刷用の見た目になってしまうため（NOTES.md「HTMLの見せ方」）。
//! 撮ったものは縦`SEGMENT`ずつのPNGに分けて置く（長いページを1枚で持つと読み込みが重い）。

use std::fs;
use std::io::{BufRead, BufReader, PipeReader, PipeWriter, Write};
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};

/// ページを組む画面の幅（CSSの画素）。よくあるノートPCのブラウザの幅。
pub const WIDTH: u32 = 1280;
/// 画面の高さ（CSSの画素）。`100vh`の高さになる。
const VIEW_HEIGHT: u32 = 800;
/// 1画素を何画素で撮るか。端末いっぱいに広げても文字がぼやけないよう、2倍の細かさで撮る。
pub const SCALE: u32 = 2;
/// 1枚のPNGに撮る高さ（等倍の時のCSSの画素）。
const SEGMENT: u32 = 2048;
/// 撮る高さの上限（CSSの画素）。これより長いページは先頭からここまで。
const MAX_HEIGHT: u32 = 200_000;
/// 読み込みが終わる（`load`）のを待つ長さ。外の画像などで終わらないページは、待たずに撮る。
const LOAD_WAIT: Duration = Duration::from_secs(15);
/// 返事を待つ間に、止められたかを見る間隔。
const TICK: Duration = Duration::from_millis(20);

/// 撮り方。
#[derive(Debug, Clone, Copy)]
pub struct Page {
    /// 偽ならスクリプトを止めて描く
    pub javascript: bool,
    /// 拡大率（%）。ブラウザの拡大縮小と同じく、画面の幅を`WIDTH`÷拡大率にして組み、
    /// その分細かく撮る（撮った画像の幅はいつも`WIDTH`×`SCALE`）
    pub zoom: u16,
}

/// `input`（HTML）を撮り、`out`のフォルダに`0000.png`から順に置く。
/// `cancel`が立つか`deadline`を過ぎたらやめる。
pub fn capture(
    browser: &str,
    profile: &Path,
    input: &Path,
    out: &Path,
    page: Page,
    cancel: &AtomicBool,
    deadline: Instant,
) -> Result<()> {
    let zoom = f64::from(page.zoom.max(10)) / 100.0;
    let width = (f64::from(WIDTH) / zoom).round() as u32;
    let view_height = (f64::from(VIEW_HEIGHT) / zoom).round() as u32;
    let segment = ((f64::from(SEGMENT) / zoom).round() as u32).max(1);
    let scale = f64::from(SCALE) * zoom;
    let mut cdp = Cdp::start(browser, profile, cancel, deadline)?;
    let targets = cdp.call("Target.getTargets", json!({}), None)?;
    let target = targets["targetInfos"]
        .as_array()
        .and_then(|t| t.iter().find(|t| t["type"] == "page"))
        .and_then(|t| t["targetId"].as_str())
        .ok_or_else(|| anyhow!("Chromeにページがありません"))?
        .to_string();
    let attached = cdp.call(
        "Target.attachToTarget",
        json!({ "targetId": target, "flatten": true }),
        None,
    )?;
    let session = attached["sessionId"]
        .as_str()
        .ok_or_else(|| anyhow!("Chromeのページにつなげません"))?
        .to_string();
    let s = Some(session.as_str());
    cdp.call("Page.enable", json!({}), s)?;
    cdp.call(
        "Emulation.setDeviceMetricsOverride",
        json!({ "width": width, "height": view_height, "deviceScaleFactor": scale, "mobile": false }),
        s,
    )?;
    if !page.javascript {
        cdp.call(
            "Emulation.setScriptExecutionDisabled",
            json!({ "value": true }),
            s,
        )?;
    }
    let navigated = cdp.call("Page.navigate", json!({ "url": file_url(input) }), s)?;
    if let Some(e) = navigated["errorText"].as_str() {
        bail!("ChromeでHTMLを開けません（{e}）");
    }
    cdp.wait_load(LOAD_WAIT)?;

    let metrics = cdp.call("Page.getLayoutMetrics", json!({}), s)?;
    let height = metrics["cssContentSize"]["height"]
        .as_f64()
        .unwrap_or(0.0)
        .ceil()
        .clamp(1.0, f64::from(MAX_HEIGHT)) as u32;
    fs::create_dir_all(out)?;
    for (i, y) in (0..height).step_by(segment as usize).enumerate() {
        let h = segment.min(height - y);
        let shot = cdp.call(
            "Page.captureScreenshot",
            json!({
                "format": "png",
                "captureBeyondViewport": true,
                "clip": { "x": 0, "y": y, "width": width, "height": h, "scale": 1 },
            }),
            s,
        )?;
        let data = shot["data"]
            .as_str()
            .ok_or_else(|| anyhow!("Chromeが画像を返しませんでした"))?;
        let png = base64(data).ok_or_else(|| anyhow!("Chromeの返した画像を読めません"))?;
        fs::write(out.join(segment_name(i)), png)?;
    }
    let _ = cdp.call("Browser.close", json!({}), None);
    cdp.finish();
    Ok(())
}

/// `i`枚目（0始まり）のPNGの名前。名前の順が上からの順になる。
fn segment_name(i: usize) -> String {
    format!("{i:04}.png")
}

/// 撮ったフォルダのPNGを上から順に並べる。
pub fn segments(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut found: Vec<PathBuf> = fs::read_dir(dir)
        .with_context(|| format!("{}を読めません", dir.display()))?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "png"))
        .collect();
    found.sort();
    if found.is_empty() {
        bail!("撮った画像がありません");
    }
    Ok(found)
}

/// パイプでつないだChrome。捨てると、起動したものをまとめて止める。
struct Cdp<'a> {
    child: Option<Child>,
    to: PipeWriter,
    from: Receiver<Value>,
    next: u64,
    loaded: bool,
    cancel: &'a AtomicBool,
    deadline: Instant,
}

impl<'a> Cdp<'a> {
    fn start(
        browser: &str,
        profile: &Path,
        cancel: &'a AtomicBool,
        deadline: Instant,
    ) -> Result<Self> {
        // Chromeは3番から読み、4番へ書く（`--remote-debugging-pipe`の決まり）
        let (chrome_reads, to) = std::io::pipe()?;
        let (from, chrome_writes) = std::io::pipe()?;
        let (r, w) = (chrome_reads.as_raw_fd(), chrome_writes.as_raw_fd());
        let mut command = Command::new(browser);
        command
            .args([
                "--headless",
                "--disable-gpu",
                "--no-first-run",
                "--no-default-browser-check",
                "--hide-scrollbars",
                "--mute-audio",
                "--remote-debugging-pipe",
            ])
            // 利用者が開いているChromeと混ざらないよう、設定フォルダを分ける
            .arg(format!("--user-data-dir={}", profile.display()))
            .arg("about:blank")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            // 実体を子として起動するので、まとめて止められるように組を分ける
            .process_group(0);
        // SAFETY: forkの後、execの前に呼ばれる。使うのは非同期シグナル安全なdup2・closeだけ
        unsafe {
            command.pre_exec(move || {
                // 3番・4番が元の番号と重なっても壊さないよう、いったん離れた番号へ移す
                if dup2(r, 1000) < 0 || dup2(w, 1001) < 0 || dup2(1000, 3) < 0 || dup2(1001, 4) < 0
                {
                    return Err(std::io::Error::last_os_error());
                }
                close(1000);
                close(1001);
                Ok(())
            });
        }
        let child = command
            .spawn()
            .map_err(|e| anyhow!("{browser}を起動できません: {e}"))?;
        drop((chrome_reads, chrome_writes));
        Ok(Self {
            child: Some(child),
            to,
            from: read_messages(from),
            next: 0,
            loaded: false,
            cancel,
            deadline,
        })
    }

    /// 命令を送り、その返事を待つ。間に届いた知らせは`note`で見る。
    fn call(&mut self, method: &str, params: Value, session: Option<&str>) -> Result<Value> {
        self.next += 1;
        let id = self.next;
        let mut message = json!({ "id": id, "method": method, "params": params });
        if let Some(s) = session {
            message["sessionId"] = s.into();
        }
        let mut bytes = serde_json::to_vec(&message)?;
        bytes.push(0);
        self.to
            .write_all(&bytes)
            .map_err(|_| anyhow!("Chromeが途中で終わりました"))?;
        loop {
            let Some(m) = self.receive(self.deadline)? else {
                continue;
            };
            if m["id"] == id {
                if let Some(e) = m.get("error") {
                    bail!("Chromeが{method}を断りました（{}）", e["message"]);
                }
                return Ok(m["result"].clone());
            }
            self.note(&m);
        }
    }

    /// ページの読み込みが終わるのを、`limit`まで待つ。
    fn wait_load(&mut self, limit: Duration) -> Result<()> {
        let until = (Instant::now() + limit).min(self.deadline);
        while !self.loaded && Instant::now() < until {
            if let Some(m) = self.receive(until)? {
                self.note(&m);
            }
        }
        Ok(())
    }

    fn note(&mut self, m: &Value) {
        if m["method"] == "Page.loadEventFired" {
            self.loaded = true;
        }
    }

    /// 届いたものを1つ。`until`までに無ければ`None`（その時に止められていれば誤り）。
    fn receive(&mut self, until: Instant) -> Result<Option<Value>> {
        loop {
            if self.cancel.load(Ordering::Relaxed) {
                bail!("変換をやめました");
            }
            let now = Instant::now();
            if now >= self.deadline {
                bail!("Chromeが時間内に撮り終えませんでした");
            }
            if now >= until {
                return Ok(None);
            }
            match self.from.recv_timeout(TICK) {
                Ok(m) => return Ok(Some(m)),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => bail!("Chromeが途中で終わりました"),
            }
        }
    }

    /// 閉じるよう頼んだ後、少し待ってから終わらせる。
    fn finish(&mut self) {
        let until = Instant::now() + Duration::from_secs(2);
        if let Some(child) = &mut self.child {
            while Instant::now() < until {
                if let Ok(Some(_)) = child.try_wait() {
                    self.child = None;
                    return;
                }
                thread::sleep(TICK);
            }
        }
    }
}

impl Drop for Cdp<'_> {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            crate::convert::kill_group(&mut child);
        }
    }
}

/// Chromeが書く、0の1バイトで区切られたJSONを読み続ける。
fn read_messages(from: PipeReader) -> Receiver<Value> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut reader = BufReader::new(from);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match reader.read_until(0, &mut buf) {
                Ok(0) | Err(_) => return,
                Ok(_) => {
                    if buf.last() == Some(&0) {
                        buf.pop();
                    }
                    if let Ok(v) = serde_json::from_slice(&buf)
                        && tx.send(v).is_err()
                    {
                        return;
                    }
                }
            }
        }
    });
    rx
}

unsafe extern "C" {
    fn dup2(old: i32, new: i32) -> i32;
    fn close(fd: i32) -> i32;
}

/// base64をほどく（Chromeが画像を返す形）。正しくなければ`None`。
fn base64(text: &str) -> Option<Vec<u8>> {
    fn value(c: u8) -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32)
    }
    let bytes = text.trim_end_matches('=').as_bytes();
    let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
    for chunk in bytes.chunks(4) {
        let mut n = 0u32;
        for (i, &c) in chunk.iter().enumerate() {
            n |= value(c)? << (18 - 6 * i);
        }
        let take = match chunk.len() {
            4 => 3,
            3 => 2,
            2 => 1,
            _ => return None,
        };
        out.extend_from_slice(&n.to_be_bytes()[1..1 + take]);
    }
    Some(out)
}

fn file_url(path: &Path) -> String {
    crate::convert::file_url(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_decodes() {
        assert_eq!(base64("aGVsbG8=").unwrap(), b"hello");
        assert_eq!(base64("aGVsbG8h").unwrap(), b"hello!");
        assert_eq!(base64("aGk=").unwrap(), b"hi");
        assert_eq!(base64("").unwrap(), b"");
        assert!(base64("a").is_none());
        assert!(base64("a*==").is_none());
    }

    #[test]
    fn segments_sort_by_name() {
        assert!(segment_name(2) < segment_name(10));
    }
}
