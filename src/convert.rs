//! PowerPointをPDFに、HTMLを縦に続く画像にする。PowerPointは見た目も文字もPDFの仕組みに渡して出す。
//! PowerPointはLibreOffice（`soffice`）で、HTMLは画面なしのChrome（Chromium）で撮る（`chrome`）。
//! 変換は時間がかかるので結果を`~/.cache/folio/slides`に置き、ファイルが変わるまで使い回す。
//! ファイラーからは裏で動かし（`Job`）、別の項目へ移ったら止める。

use std::fs::{self, DirBuilder, File, TryLockError};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{ErrorKind, Read};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, anyhow, bail};

use crate::chrome;

/// 変換を諦めるまでの時間。
const TIMEOUT: Duration = Duration::from_secs(120);
/// 終わったか・止められたかを見る間隔。
const TICK: Duration = Duration::from_millis(20);
/// 取っておく変換結果の数と期間。
const KEEP_FILES: usize = 50;
const KEEP_FOR: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// 途中で落ちて残った作業用フォルダを片付けるまでの時間。
const KEEP_WORK: Duration = Duration::from_secs(60 * 60);

/// 変換先の指定。非表示のスライドも出す（既定では黙って抜け、枚数がずれる）。
const CONVERT_TO: &str =
    r#"pdf:impress_pdf_Export:{"ExportHiddenSlides":{"type":"boolean","value":"true"}}"#;

/// HTMLを変換するのに探すコマンド（先に見つかったもの）。
const BROWSERS: [&str; 4] = [
    "google-chrome",
    "google-chrome-stable",
    "chromium",
    "chromium-browser",
];

/// folio専用のLibreOfficeの設定。プレビューするだけで、マクロが動いたり
/// 外のサーバーの画像を取りに行ったりしないようにする。
const PROFILE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<oor:items xmlns:oor="http://openoffice.org/2001/registry" xmlns:xs="http://www.w3.org/2001/XMLSchema" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
<item oor:path="/org.openoffice.Office.Common/Security/Scripting"><prop oor:name="MacroSecurityLevel" oor:op="fuse"><value>3</value></prop></item>
<item oor:path="/org.openoffice.Office.Common/Security/Scripting"><prop oor:name="DisableMacrosExecution" oor:op="fuse"><value>true</value></prop></item>
<item oor:path="/org.openoffice.Office.Common/Security/Scripting"><prop oor:name="BlockUntrustedRefererLinks" oor:op="fuse"><value>true</value></prop></item>
</oor:items>
"#;

/// 何をPDFにするか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// PowerPoint（LibreOfficeで変換）
    Slides,
    /// HTML（Chromeで画面の見た目を撮る）。`javascript`が偽ならスクリプトを止めて描く。
    /// `zoom`は拡大率（%。ブラウザの拡大縮小と同じ）
    Html { javascript: bool, zoom: u16 },
}

impl Kind {
    /// 変換に使うコマンド。HTMLはPATHからChromeかChromiumを探す。
    fn program(self) -> Result<String> {
        match self {
            Kind::Slides => Ok("soffice".into()),
            Kind::Html { .. } => find_browser()
                .ok_or_else(|| anyhow!("HTMLの見た目を出すにはGoogle ChromeかChromiumが要ります")),
        }
    }

    /// 待つ間に出す、何で変換しているか。
    pub fn tool_name(self) -> &'static str {
        match self {
            Kind::Slides => "LibreOffice",
            Kind::Html { .. } => "Chrome",
        }
    }
}

/// HTMLの拡大率（%）の段階。ブラウザの拡大縮小と同じ並び。
const ZOOMS: [u16; 15] = [
    25, 33, 50, 67, 75, 80, 90, 100, 110, 125, 150, 175, 200, 250, 300,
];

/// いまのHTMLの拡大率（%）。folioを閉じるまで、全画面とプレビューに効く。
static HTML_ZOOM: AtomicU16 = AtomicU16::new(100);
/// 起動した時の拡大率（設定の`view.html_zoom`）。`0`で戻る先。
static HTML_ZOOM_START: AtomicU16 = AtomicU16::new(100);

/// 起動した時の拡大率を決める（設定から）。
pub fn start_html_zoom(zoom: u16) {
    HTML_ZOOM_START.store(zoom, Ordering::Relaxed);
    HTML_ZOOM.store(zoom, Ordering::Relaxed);
}

pub fn html_zoom() -> u16 {
    HTML_ZOOM.load(Ordering::Relaxed)
}

/// HTMLの拡大率を、`step`が正なら1段大きく、負なら1段小さく、0なら起動した時の拡大率にする。
/// 変わったら`true`。
pub fn zoom_html(step: i32) -> bool {
    let now = html_zoom();
    let next = zoomed(now, step, HTML_ZOOM_START.load(Ordering::Relaxed));
    HTML_ZOOM.store(next, Ordering::Relaxed);
    next != now
}

/// HTMLの拡大率を`zoom`（%）に戻す。
pub fn set_html_zoom(zoom: u16) {
    HTML_ZOOM.store(zoom, Ordering::Relaxed);
}

fn zoomed(now: u16, step: i32, start: u16) -> u16 {
    let at = ZOOMS
        .iter()
        .position(|&z| z >= now)
        .unwrap_or(ZOOMS.len() - 1);
    match step.signum() {
        0 => start,
        // 段の間の値（設定の60など）から大きくする時は、すぐ上の段へ
        1 if ZOOMS[at] > now => ZOOMS[at],
        1 => ZOOMS[(at + 1).min(ZOOMS.len() - 1)],
        _ => ZOOMS[at.saturating_sub(1)],
    }
}

fn find_browser() -> Option<String> {
    let dirs: Vec<PathBuf> = std::env::split_paths(&std::env::var_os("PATH")?).collect();
    BROWSERS.iter().find_map(|name| {
        dirs.iter()
            .map(|d| d.join(name))
            .find(|p| p.is_file())
            .map(|p| p.display().to_string())
    })
}

/// 変換結果の置き場所。`$XDG_CACHE_HOME/folio/slides`、無ければ`~/.cache/folio/slides`
/// （HTMLも同じ場所。名前はPowerPointだけを扱っていた頃のまま）。
fn cache_dir() -> Result<PathBuf> {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .ok_or_else(|| anyhow!("変換結果の置き場所が分かりません（HOMEがありません）"))?;
    Ok(base.join("folio").join("slides"))
}

/// `path`の今の中身に対応する変換結果の場所（まだ無いこともある）。PowerPointはPDFのファイル、
/// HTMLは撮った画像を置くフォルダ（`chrome::segments`で読む）。
/// ファイルの更新日時か大きさ、HTMLならスクリプトを動かすかが変わると別の場所になる。
pub fn output_path(path: &Path, kind: Kind) -> Result<PathBuf> {
    output_path_in(&cache_dir()?, path, kind)
}

fn output_path_in(cache: &Path, path: &Path, kind: Kind) -> Result<PathBuf> {
    let why = || format!("{}を読めません", path.display());
    let full = fs::canonicalize(path).with_context(why)?;
    let meta = fs::metadata(&full).with_context(why)?;
    let mut hasher = DefaultHasher::new();
    full.hash(&mut hasher);
    meta.len().hash(&mut hasher);
    meta.modified().ok().hash(&mut hasher);
    // PowerPointは前からの変換結果をそのまま使えるよう、種類を混ぜない
    let extension = match kind {
        Kind::Slides => "pdf",
        Kind::Html { javascript, zoom } => {
            ("html", javascript, chrome::WIDTH, chrome::SCALE).hash(&mut hasher);
            // 等倍は拡大縮小を足す前と同じ場所（撮ったものを無駄にしない）
            if zoom != 100 {
                zoom.hash(&mut hasher);
            }
            "web"
        }
    };
    Ok(cache.join(format!("{:016x}.{extension}", hasher.finish())))
}

/// 変換して、その場所を返す。終わるまで待つ（変換済みならすぐ返る）。
pub fn to_pdf(path: &Path, kind: Kind) -> Result<PathBuf> {
    convert(
        &cache_dir()?,
        path,
        kind,
        &kind.program()?,
        &AtomicBool::new(false),
    )
}

/// 裏で動かす変換。捨てると変換を止める。
pub struct Job {
    result: Receiver<Result<PathBuf, String>>,
    cancel: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Job {
    /// `delay`だけ待ってから変換を始める（一覧を流し見る間に次々と走らせないため）。
    pub fn start(path: &Path, kind: Kind, delay: Duration) -> Self {
        let (tx, result) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let (path, flag) = (path.to_path_buf(), Arc::clone(&cancel));
        let thread = thread::spawn(move || {
            let started = Instant::now();
            while started.elapsed() < delay {
                if flag.load(Ordering::Relaxed) {
                    return;
                }
                thread::sleep(TICK);
            }
            let done = cache_dir().and_then(|dir| {
                let program = kind.program()?;
                convert(&dir, &path, kind, &program, &flag)
            });
            let _ = tx.send(done.map_err(|e| format!("{e:#}")));
        });
        Self {
            result,
            cancel,
            thread: Some(thread),
        }
    }

    /// 終わっていれば結果（一度だけ）。まだなら`None`。
    pub fn poll(&self) -> Option<Result<PathBuf, String>> {
        match self.result.try_recv() {
            Ok(r) => Some(r),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err("変換が途中で止まりました".into())),
        }
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        // 変換の後始末（子プロセスを止めて作業用フォルダを消す）を待つ
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn check(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        bail!("変換をやめました");
    }
    Ok(())
}

/// `program`で変換する（`kind`の既定のコマンドの代わりに、テストで別のものを渡せる）。
fn convert(
    cache: &Path,
    path: &Path,
    kind: Kind,
    program: &str,
    cancel: &AtomicBool,
) -> Result<PathBuf> {
    let pdf = output_path_in(cache, path, kind)?;
    if pdf.exists() {
        return Ok(pdf);
    }
    if kind == Kind::Slides {
        check_contents(path)?;
    }
    // 中身は文書そのものなので、自分だけが読める場所に置く
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(cache)
        .with_context(|| format!("{}を作れません", cache.display()))?;

    // LibreOfficeは同じ設定フォルダを同時に使えないので、folioどうしで順番を待つ
    let lock = File::create(cache.join("lock"))?;
    loop {
        match lock.try_lock() {
            Ok(()) => break,
            Err(TryLockError::WouldBlock) => {
                check(cancel)?;
                thread::sleep(TICK);
            }
            Err(TryLockError::Error(e)) => return Err(e.into()),
        }
    }
    if pdf.exists() {
        return Ok(pdf); // 待っている間に別のfolioが変換した
    }
    check(cancel)?;
    prune(cache);

    let work = WorkDir::new(cache)?;
    let input = fs::canonicalize(path)?;
    if let Kind::Html { javascript, zoom } = kind {
        let out = work.0.join("out");
        let deadline = Instant::now() + TIMEOUT;
        let profile = work.0.join("profile");
        let page = chrome::Page { javascript, zoom };
        chrome::capture(program, &profile, &input, &out, page, cancel, deadline)?;
        fs::rename(&out, &pdf)?;
        return Ok(pdf);
    }
    let mut child = spawn_soffice(program, cache, &work.0, &input)?;
    let status = wait(&mut child, cancel)?;
    let made = fs::read_dir(&work.0)?
        .flatten()
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|e| e == "pdf"));
    match made {
        Some(made) => fs::rename(&made, &pdf)?,
        // 失敗しても0で終わることがあるので、出来たかどうかで見る
        None => bail!(
            "LibreOfficeで変換できません（壊れているか、libreoffice-impressが入っていない。{status}）"
        ),
    }
    Ok(pdf)
}

/// 中身がPowerPointらしいか先に見る（違うとLibreOfficeが別の種類の文書として開いてしまう）。
fn check_contents(path: &Path) -> Result<()> {
    let mut head = [0u8; 4];
    let n = File::open(path)
        .and_then(|f| f.take(4).read(&mut head))
        .with_context(|| format!("{}を読めません", path.display()))?;
    let zip = head[..n] == *b"PK\x03\x04";
    let ole = head[..n] == [0xd0, 0xcf, 0x11, 0xe0];
    let old = path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("ppt") || e.eq_ignore_ascii_case("pps"));
    if ole && !old {
        bail!("パスワードで保護されているか、古い形式です");
    }
    if !zip && !ole {
        bail!("PowerPointのファイルではないか、壊れています");
    }
    Ok(())
}

/// 変換1回分の作業用フォルダ。捨てると消える。
struct WorkDir(PathBuf);

impl WorkDir {
    fn new(cache: &Path) -> Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = cache.join(format!("work-{}-{n}", std::process::id()));
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn spawn_soffice(soffice: &str, cache: &Path, out: &Path, input: &Path) -> Result<Child> {
    // 利用者が開いているLibreOfficeと混ざらないよう、設定フォルダを分ける
    let profile = cache.join("profile");
    let settings = profile.join("user").join("registrymodifications.xcu");
    if !settings.exists() {
        fs::create_dir_all(profile.join("user"))?;
        fs::write(&settings, PROFILE)?;
    }
    let mut command = Command::new(soffice);
    command
        .arg(format!("-env:UserInstallation={}", file_url(&profile)))
        .args(["--headless", "--norestore", "--convert-to", CONVERT_TO])
        .arg("--outdir")
        .arg(out)
        .arg(input);
    match spawn(command) {
        Ok(child) => Ok(child),
        Err(e) if e.kind() == ErrorKind::NotFound => bail!(
            "PowerPointを見るにはLibreOfficeが要ります（Debian/Ubuntuならsudo apt install libreoffice-impress poppler-utils）"
        ),
        Err(e) => bail!("LibreOfficeを起動できません: {e}"),
    }
}

fn spawn(mut command: Command) -> std::io::Result<Child> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        // 実体を子として起動するので、まとめて止められるように組を分ける
        .process_group(0)
        .spawn()
}

/// 終わるのを待つ。止められたか時間切れなら、起動したものをまとめて止める。
fn wait(child: &mut Child, cancel: &AtomicBool) -> Result<ExitStatus> {
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        let late = started.elapsed() > TIMEOUT;
        if late || cancel.load(Ordering::Relaxed) {
            kill_group(child);
            check(cancel)?;
            bail!("変換が{}秒で終わりませんでした", TIMEOUT.as_secs());
        }
        thread::sleep(TICK);
    }
}

/// `child`の組（`process_group(0)`で起動したもの）をまとめて止める。
pub(crate) fn kill_group(child: &mut Child) {
    let _ = Command::new("kill")
        .args(["-KILL", "--", &format!("-{}", child.id())])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _ = child.kill();
    let _ = child.wait();
}

/// 古い変換結果と、途中で落ちて残った作業用フォルダを消す。
fn prune(cache: &Path) {
    let Ok(entries) = fs::read_dir(cache) else {
        return;
    };
    let now = SystemTime::now();
    let mut pdfs = Vec::new();
    for e in entries.flatten() {
        let Ok(modified) = e.metadata().and_then(|m| m.modified()) else {
            continue;
        };
        let age = now.duration_since(modified).unwrap_or_default();
        let path = e.path();
        if path.extension().is_some_and(|x| x == "pdf" || x == "web") {
            pdfs.push((age, path));
        } else if e.file_name().to_string_lossy().starts_with("work-") && age > KEEP_WORK {
            let _ = fs::remove_dir_all(path);
        }
    }
    pdfs.sort();
    for (i, (age, path)) in pdfs.iter().enumerate() {
        // これから1つ増えるので、その分も空ける
        if i + 1 >= KEEP_FILES || *age > KEEP_FOR {
            if path.is_dir() {
                let _ = fs::remove_dir_all(path);
            } else {
                let _ = fs::remove_file(path);
            }
        }
    }
}

/// `file://`のURLにする（英数字と一部の記号以外は%で表す）。
pub(crate) fn file_url(path: &Path) -> String {
    let mut url = String::from("file://");
    for &b in path.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"/-_.~".contains(&b) {
            url.push(char::from(b));
        } else {
            url.push_str(&format!("%{b:02X}"));
        }
    }
    url
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    struct Temp(PathBuf);

    impl Temp {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("folio-office-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn file(&self, name: &str, body: &[u8]) -> PathBuf {
            let p = self.0.join(name);
            fs::write(&p, body).unwrap();
            p
        }

        /// LibreOfficeの代わりに動かすスクリプト（`$out`が出力先）。
        fn fake(&self, body: &str) -> String {
            let p = self.file(
                "fake-soffice",
                format!("#!/bin/sh\nwhile [ $# -gt 1 ]; do [ \"$1\" = --outdir ] && out=$2; shift; done\n{body}\n").as_bytes(),
            );
            fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
            p.display().to_string()
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    static GO: AtomicBool = AtomicBool::new(false);

    #[test]
    fn converts_once_and_again_when_the_file_changes() {
        let t = Temp::new("cache");
        let cache = t.0.join("cache");
        let count = t.0.join("count");
        let fake = t.fake(&format!(
            "echo x >> {}; echo pdf > \"$out/a.pdf\"",
            count.display()
        ));
        let src = t.file("a.pptx", b"PK\x03\x04one");
        let first = convert(&cache, &src, Kind::Slides, &fake, &GO).unwrap();
        assert_eq!(
            convert(&cache, &src, Kind::Slides, &fake, &GO).unwrap(),
            first
        );
        assert_eq!(fs::read_to_string(&count).unwrap().lines().count(), 1);
        t.file("a.pptx", b"PK\x03\x04longer");
        let second = convert(&cache, &src, Kind::Slides, &fake, &GO).unwrap();
        assert_ne!(first, second);
        assert_eq!(fs::read_to_string(&count).unwrap().lines().count(), 2);
        // 自分だけが読める場所に置き、作業用フォルダは残さない
        let mode = fs::metadata(&cache).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
        assert!(
            fs::read_dir(&cache)
                .unwrap()
                .flatten()
                .all(|e| { !e.file_name().to_string_lossy().starts_with("work-") })
        );
    }

    #[test]
    fn reports_missing_libreoffice_and_failed_conversion() {
        let t = Temp::new("fail");
        let cache = t.0.join("cache");
        let src = t.file("a.pptx", b"PK\x03\x04");
        let e = convert(&cache, &src, Kind::Slides, "/nonexistent/soffice", &GO).unwrap_err();
        assert!(e.to_string().contains("LibreOfficeが要ります"), "{e}");
        let fake = t.fake("exit 0");
        let e = convert(&cache, &src, Kind::Slides, &fake, &GO).unwrap_err();
        assert!(e.to_string().contains("変換できません"), "{e}");
    }

    #[test]
    fn rejects_files_that_are_not_powerpoint() {
        let t = Temp::new("contents");
        assert!(check_contents(&t.file("a.pptx", b"hello")).is_err());
        assert!(check_contents(&t.file("b.pptx", b"")).is_err());
        let ole = b"\xd0\xcf\x11\xe0rest";
        let e = check_contents(&t.file("c.pptx", ole)).unwrap_err();
        assert!(e.to_string().contains("パスワード"), "{e}");
        assert!(check_contents(&t.file("d.PPT", ole)).is_ok());
        assert!(check_contents(&t.file("e.pptx", b"PK\x03\x04")).is_ok());
    }

    #[test]
    fn cancelling_kills_the_whole_group() {
        let t = Temp::new("cancel");
        let cache = t.0.join("cache");
        let pid = t.0.join("pid");
        // 実体は孫のプロセスとして動く（sofficeと同じ形）
        let fake = t.fake(&format!(
            "sh -c 'echo $$ > {}; exec sleep 60' & wait",
            pid.display()
        ));
        let src = t.file("a.pptx", b"PK\x03\x04");
        let cancel = AtomicBool::new(false);
        let started = Instant::now();
        thread::scope(|s| {
            let h = s.spawn(|| convert(&cache, &src, Kind::Slides, &fake, &cancel));
            while fs::read_to_string(&pid)
                .unwrap_or_default()
                .trim()
                .is_empty()
            {
                assert!(started.elapsed() < Duration::from_secs(10));
                thread::sleep(TICK);
            }
            cancel.store(true, Ordering::Relaxed);
            assert!(h.join().unwrap().is_err());
        });
        assert!(started.elapsed() < Duration::from_secs(10));
        let pid = fs::read_to_string(&pid).unwrap();
        let stat = format!("/proc/{}/stat", pid.trim());
        // 止まるまで少しかかることがある。ゾンビ（Z）は止まったものとみなす
        let gone = (0..100).any(|_| {
            thread::sleep(TICK);
            fs::read_to_string(&stat).map_or(true, |s| s.contains(") Z "))
        });
        assert!(gone);
    }

    #[test]
    fn html_goes_to_its_own_place() {
        let t = Temp::new("html");
        let cache = t.0.join("cache");
        let src = t.file("a.html", b"<!DOCTYPE html><p>x</p>");
        let html = |javascript, zoom| Kind::Html { javascript, zoom };
        let on = output_path_in(&cache, &src, html(true, 100)).unwrap();
        let off = output_path_in(&cache, &src, html(false, 100)).unwrap();
        assert_ne!(on, off);
        assert_ne!(output_path_in(&cache, &src, html(true, 150)).unwrap(), on);
        assert!(on.extension().is_some_and(|e| e == "web"));
        assert_ne!(output_path_in(&cache, &src, Kind::Slides).unwrap(), on);
    }

    /// このPCにChromeがあれば、実物で撮る（スクリプトの有無で縦の長さが変わる）。
    #[test]
    fn captures_html_with_chrome() {
        let Some(browser) = find_browser() else {
            return;
        };
        let t = Temp::new("chrome");
        let cache = t.0.join("cache");
        let rows: String = (0..200).map(|i| format!("<p>{i}</p>")).collect();
        let body = format!(
            "<!DOCTYPE html><body style=\"margin:0\"><script>document.write('{rows}')</script><p>x</p></body>"
        );
        let src = t.file("a b.html", body.as_bytes());
        let height = |javascript| {
            let kind = Kind::Html {
                javascript,
                zoom: 100,
            };
            let dir = convert(&cache, &src, kind, &browser, &GO).unwrap();
            chrome::segments(&dir)
                .unwrap()
                .iter()
                .map(|p| image::image_dimensions(p).unwrap())
                .inspect(|&(w, _)| assert_eq!(w, chrome::WIDTH * chrome::SCALE))
                .map(|(_, h)| h)
                .sum::<u32>()
        };
        let (with, without) = (height(true), height(false));
        assert!(with > without * 10, "{with} {without}");
        // 作業用フォルダは残さない
        assert!(
            fs::read_dir(&cache)
                .unwrap()
                .flatten()
                .all(|e| !e.file_name().to_string_lossy().starts_with("work-"))
        );
    }

    #[test]
    fn zoom_steps_like_a_browser() {
        assert_eq!(zoomed(100, 1, 100), 110);
        assert_eq!(zoomed(100, -1, 100), 90);
        assert_eq!(zoomed(300, 1, 100), 300);
        assert_eq!(zoomed(50, -1, 100), 33);
        assert_eq!(zoomed(25, -1, 100), 25);
        assert_eq!(zoomed(175, 0, 100), 100);
        // 0は起動した時の拡大率へ。段の間の値からは隣の段へ
        assert_eq!(zoomed(175, 0, 50), 50);
        assert_eq!(zoomed(60, 1, 60), 67);
        assert_eq!(zoomed(60, -1, 60), 50);
    }

    #[test]
    fn file_url_escapes() {
        assert_eq!(
            file_url(Path::new("/a b/日/c.d")),
            "file:///a%20b/%E6%97%A5/c.d"
        );
    }
}
