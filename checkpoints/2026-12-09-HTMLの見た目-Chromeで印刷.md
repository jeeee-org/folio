# HTMLの見た目 — Chromeで印刷（2026-12-09）

## 依頼
「HTMLもfolio内でブラウザのような見た目で見るようにできるか。編集を押すと従来のHTMLの文法テキストでよい」。見立て（画面なしのChromeでPDFにしてPDFの仕組みに載せる）を示し、「お勧めどおりで進めて」で決定。お勧めの中身 = 長いページは紙の大きさで区切る／JavaScriptは既定で止め、設定で動かす。P13（HTMLの見た目を出す）として起票。

## 調べたこと
- このPCには`google-chrome`（158）と`firefox`がある。`google-chrome --headless --print-to-pdf`で、CSS・角丸の背景・表・日本語・JavaScriptで足した要素まで出た。1枚で約0.5秒。
- `--blink-settings=scriptEnabled=false`を付けると終了コード0のままPDFが出来ない。`--disable-javascript`は効かない。CSPのmetaと`<base>`を頭に足した写しなら、スクリプトだけ止まり、相対パスのCSS・画像（空白を含むフォルダ名でも）は効いた。

## 変えたこと
- `src/office.rs`を`src/convert.rs`へ改名し、`Kind`（`Slides`／`Html { javascript }`）で変換を分けた。HTMLはPATHから`google-chrome`・`google-chrome-stable`・`chromium`・`chromium-browser`の順に探す。`--user-data-dir`は変換ごとの作業用フォルダ。結果の場所の鍵にJavaScriptの有無を混ぜた（PowerPointの鍵は前のまま）。
- `Format::Html`（html・htm・xhtml）。文字の表示は色付きのソース。`is_paged`に入れ、ページの見出しの有無は`text_has_pages`で分けた。
- `pageview::run`に`editable`と最初の知らせを渡せるようにし、HTMLでは`e`で`Exit::Edit`を返す。`view_pages`がエディタを開き、閉じたら変換し直して見ていたページを保つ。
- 描けない端末・Chromeが無い時は、全画面ではソースに理由を添えて出し、ファイラーのプレビューではソースを出す。
- 設定`[view] html_javascript`（既定false）。README・版0.10.0。

## 確かめたこと
- `cargo fmt`・`cargo clippy --all-targets -- -D warnings`・`cargo test`（148件）が通る。HTMLの変換（スクリプトの有無で別の場所・写しを開く）と、`<!DOCTYPE>`の後に足す処理のテストを足した。
- tmuxの中（ブロック文字）で: `folio view`のソース表示 → `i`で見た目 → `e`でvim → 閉じて見た目に戻る、が動いた。既定ではJavaScriptで足した行が出ず、`html_javascript = true`では出た。作業用フォルダは残らない。ファイラーのプレビューはソース。PATHにChromeが無いと全画面で「HTMLの見た目を出すにはGoogle ChromeかChromiumが要ります」とソースが出た。
- `cargo install --path . --force`で0.10.0をこのPCに入れた。Ghosttyでの確認は利用者に頼む。
- 気づき（今回の変更ではない）: tmuxの中で`FOLIO_GRAPHICS=sixel`にすると、ファイラーで`Enter`を押しても全画面が開かないように見える。PDFでも同じなので、NOTESの「tmuxの中で描き方を決め打ちすると問い合わせの返事を取り合う」件と見ている。

## リモートへの入れ替え（同日）
- 利用者の頼みで、リモートのLinuxの`folio`を0.9.2から0.10.0へ入れ替えた（muslで静的ビルド→別名で送りハッシュを照合→`mv`）。先で`folio --version`が0.10.0。
- 先にはChromeもChromiumも無い。なのでHTMLは今までどおり色付きのソースで出る（`folio render`で確認）。見た目で出すには先にChromeかChromiumを入れてもらう必要がある（入れるかは利用者の判断）。

## 完了（同日）
- 利用者がGhosttyでHTMLを見て「動作OK」と確認。P13（HTMLの見た目を出す）を完了とし、カードを消した。
