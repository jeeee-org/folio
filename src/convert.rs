//! PowerPointとHTMLをPDFにする。見た目も文字もPDFの仕組みに渡して出す。
//! PowerPointはLibreOffice（`soffice`）で、HTMLは画面なしのChrome（Chromium）で変換する。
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
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, anyhow, bail};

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
    /// HTML（Chromeで印刷）。`javascript`が偽ならスクリプトを止めて描く
    Html { javascript: bool },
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

/// `path`の今の中身に対応する変換結果の場所（まだ無いこともある）。
/// ファイルの更新日時か大きさ、HTMLならスクリプトを動かすかが変わると別の場所になる。
pub fn pdf_path(path: &Path, kind: Kind) -> Result<PathBuf> {
    pdf_path_in(&cache_dir()?, path, kind)
}

fn pdf_path_in(cache: &Path, path: &Path, kind: Kind) -> Result<PathBuf> {
    let why = || format!("{}を読めません", path.display());
    let full = fs::canonicalize(path).with_context(why)?;
    let meta = fs::metadata(&full).with_context(why)?;
    let mut hasher = DefaultHasher::new();
    full.hash(&mut hasher);
    meta.len().hash(&mut hasher);
    meta.modified().ok().hash(&mut hasher);
    // PowerPointは前からの変換結果をそのまま使えるよう、種類を混ぜない
    if let Kind::Html { javascript } = kind {
        ("html", javascript).hash(&mut hasher);
    }
    Ok(cache.join(format!("{:016x}.pdf", hasher.finish())))
}

/// PDFにして、その場所を返す。終わるまで待つ（変換済みならすぐ返る）。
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
    let pdf = pdf_path_in(cache, path, kind)?;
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
    let mut child = match kind {
        Kind::Slides => spawn_soffice(program, cache, &work.0, &input)?,
        Kind::Html { javascript } => spawn_browser(program, &work.0, &input, javascript)?,
    };
    let status = wait(&mut child, cancel)?;
    let made = fs::read_dir(&work.0)?
        .flatten()
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|e| e == "pdf"));
    match (made, kind) {
        (Some(made), _) => fs::rename(&made, &pdf)?,
        // 失敗しても0で終わることがあるので、出来たかどうかで見る
        (None, Kind::Slides) => bail!(
            "LibreOfficeで変換できません（壊れているか、libreoffice-impressが入っていない。{status}）"
        ),
        (None, Kind::Html { .. }) => bail!("ChromeでPDFにできませんでした（{status}）"),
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

/// 画面なしのChromeでHTMLを印刷し、`work/out.pdf`に出す。
fn spawn_browser(browser: &str, work: &Path, input: &Path, javascript: bool) -> Result<Child> {
    // スクリプトを止めるChromeの起動時の指定は、印刷まで止めてしまう（PDFが出来ない）。
    // 代わりに、スクリプトを禁じる指定を頭に足した写しを作業用フォルダに置いて開く
    let page = if javascript {
        input.to_path_buf()
    } else {
        let source = fs::read(input).with_context(|| format!("{}を読めません", input.display()))?;
        let dir = input.parent().unwrap_or(Path::new("/"));
        let copy = work.join("page.html");
        fs::write(&copy, without_scripts(&source, dir))?;
        copy
    };
    let mut command = Command::new(browser);
    command
        .args([
            "--headless",
            "--disable-gpu",
            "--no-first-run",
            "--no-default-browser-check",
            "--no-pdf-header-footer",
        ])
        // 利用者が開いているChromeと混ざらないよう、設定フォルダを分ける
        .arg(format!(
            "--user-data-dir={}",
            work.join("profile").display()
        ))
        .arg(format!("--print-to-pdf={}", work.join("out.pdf").display()))
        .arg(file_url(&page));
    match spawn(command) {
        Ok(child) => Ok(child),
        Err(e) => bail!("{browser}を起動できません: {e}"),
    }
}

/// HTMLの頭（`<!DOCTYPE>`の後）に、スクリプトを禁じる指定と、相対パスを元の場所で
/// 解くための`<base>`を足す（`<!DOCTYPE>`より前に置くと古い描き方になってしまう）。
fn without_scripts(source: &[u8], dir: &Path) -> Vec<u8> {
    let start = source.strip_prefix(b"\xef\xbb\xbf").map_or(0, |_| 3);
    let rest = &source[start..];
    let blank = rest.iter().take_while(|b| b.is_ascii_whitespace()).count();
    let doctype = rest[blank..]
        .get(..9)
        .is_some_and(|h| h.eq_ignore_ascii_case(b"<!doctype"));
    let at = if doctype {
        rest[blank..]
            .iter()
            .position(|&b| b == b'>')
            .map_or(start, |i| start + blank + i + 1)
    } else {
        start
    };
    let mut base = file_url(dir);
    if !base.ends_with('/') {
        base.push('/');
    }
    let head = format!(
        "<meta http-equiv=\"Content-Security-Policy\" content=\"script-src 'none'\"><base href=\"{base}\">"
    );
    let mut out = Vec::with_capacity(source.len() + head.len());
    out.extend_from_slice(&source[..at]);
    out.extend_from_slice(head.as_bytes());
    out.extend_from_slice(&source[at..]);
    out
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
            let _ = Command::new("kill")
                .args(["-KILL", "--", &format!("-{}", child.id())])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            let _ = child.kill();
            let _ = child.wait();
            check(cancel)?;
            bail!("変換が{}秒で終わりませんでした", TIMEOUT.as_secs());
        }
        thread::sleep(TICK);
    }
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
        if path.extension().is_some_and(|x| x == "pdf") {
            pdfs.push((age, path));
        } else if e.file_name().to_string_lossy().starts_with("work-") && age > KEEP_WORK {
            let _ = fs::remove_dir_all(path);
        }
    }
    pdfs.sort();
    for (i, (age, path)) in pdfs.iter().enumerate() {
        // これから1つ増えるので、その分も空ける
        if i + 1 >= KEEP_FILES || *age > KEEP_FOR {
            let _ = fs::remove_file(path);
        }
    }
}

/// `file://`のURLにする（英数字と一部の記号以外は%で表す）。
fn file_url(path: &Path) -> String {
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

    /// Chromeの代わりに動かすスクリプト。開いたURLを`opened`に書き、PDFを出す。
    fn fake_browser(t: &Temp) -> String {
        let p = t.file(
            "fake-chrome",
            format!(
                "#!/bin/sh\nfor a; do case $a in --print-to-pdf=*) out=${{a#--print-to-pdf=}};; file://*) url=$a;; esac; done\necho \"$url\" > {}\necho pdf > \"$out\"\n",
                t.0.join("opened").display()
            )
            .as_bytes(),
        );
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
        p.display().to_string()
    }

    #[test]
    fn converts_html_with_or_without_scripts() {
        let t = Temp::new("html");
        let cache = t.0.join("cache");
        let fake = fake_browser(&t);
        let src = t.file("a.html", b"<!DOCTYPE html><p>x</p>");
        let on = Kind::Html { javascript: true };
        let off = Kind::Html { javascript: false };
        // スクリプトを動かすなら元のファイルをそのまま開く
        let with = convert(&cache, &src, on, &fake, &GO).unwrap();
        let opened = fs::read_to_string(t.0.join("opened")).unwrap();
        assert_eq!(opened.trim(), file_url(&fs::canonicalize(&src).unwrap()));
        // 止めるなら写しを開く。結果は別の場所に置く
        let without = convert(&cache, &src, off, &fake, &GO).unwrap();
        assert_ne!(with, without);
        let opened = fs::read_to_string(t.0.join("opened")).unwrap();
        assert!(opened.trim().ends_with("/page.html"), "{opened}");
        // PowerPointとも別の場所
        assert_ne!(pdf_path_in(&cache, &src, Kind::Slides).unwrap(), with);
        // 出来なければ理由を返す
        let broken = t.fake("exit 0");
        let src = t.file("b.html", b"<p>y</p>");
        let e = convert(&cache, &src, on, &broken, &GO).unwrap_err();
        assert!(e.to_string().contains("Chrome"), "{e}");
    }

    #[test]
    fn without_scripts_goes_after_the_doctype() {
        let dir = Path::new("/a b");
        let head = "<meta http-equiv=\"Content-Security-Policy\" content=\"script-src 'none'\"><base href=\"file:///a%20b/\">";
        let run = |s: &str| String::from_utf8(without_scripts(s.as_bytes(), dir)).unwrap();
        assert_eq!(
            run("\n<!doctype html>\n<p>x"),
            format!("\n<!doctype html>{head}\n<p>x")
        );
        assert_eq!(run("<p>x"), format!("{head}<p>x"));
        assert_eq!(
            run("\u{feff}<!DOCTYPE html><p>"),
            format!("\u{feff}<!DOCTYPE html>{head}<p>")
        );
        assert!(run("").starts_with("<meta"));
    }

    #[test]
    fn file_url_escapes() {
        assert_eq!(
            file_url(Path::new("/a b/日/c.d")),
            "file:///a%20b/%E6%97%A5/c.d"
        );
    }
}
