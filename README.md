# folio

ターミナルの中で文書を読み、そのまま編集に入るための道具。Rust製。

ファイラー`folio browse`で辿り、マークダウンをVSCodeのプレビューに近い見やすさで読み、`e`でvimに入る。プレーンテキスト・ソースコード（ハイライト付き）・CSV/TSV（表）も読め、PDF・PowerPoint・HTML・画像は見た目のまま見られる。マウス操作・vimの移動の練習モードもある。

- 何を作るか: [REQUIREMENTS.md](REQUIREMENTS.md)
- 今どこにいるか: [PROGRESS.md](PROGRESS.md)

## 使い方

```bash
cargo install --path .        # ~/.cargo/bin/folio
cargo install --path . --force   # 入れ直す時。同じ版だと--force無しでは何もせずに終わる
folio view README.md          # TUIで読む。形式は拡張子で判定（md / csv / tsv / pdf / pptx / 画像 / ソースコード / それ以外はテキスト）
folio view data.txt --format csv              # 判定を上書き（markdown / code / csv / tsv / text / pdf / slides / image）
folio render --width 80 README.md | less -R   # TUIを開かずANSI出力
```

Rustの無いマシンで使う時は、手元でビルドした`~/.cargo/bin/folio`をそのまま相手の`~/.local/bin/`などへコピーすればよい（x86_64のLinuxで、相手のglibcが手元と同じか新しい場合。依存は`libc`・`libm`・`libgcc_s`だけ）。`fb`（下の「シェルから開く」）を使うなら、相手の`.bashrc`にも足す。

キーは3層。移動と検索はvim準拠、ページャ的な操作はlessと互換、アプリ操作はvimの移動キーを避ける。

| 操作 | キー |
|---|---|
| 1行／半ページ／1ページ | `j` `k`／`d` `u`（`Ctrl-d` `Ctrl-u`）／`Space` `Ctrl-f` `Ctrl-b` |
| 先頭／末尾 | `gg`／`G` |
| 次／前の見出し | `]]`／`[[` |
| 目次ペイン | `t`で開閉。中では`j` `k` `gg` `G`で選び`Enter`で飛ぶ |
| 検索 | `/`で入力、`n` `N`で次／前、`Esc`で解除。大文字を含む時だけ大小を区別 |
| URLの表示切替 | `U` |
| vimで編集／再読込 | `e`／`r` |
| 終了 | `q`（`Esc`は解除するものが無い時だけ終了） |

## PDF・PowerPoint・HTML・画像を見た目で見る

画像ファイル（png・jpg・gif・webp・bmp・svg）とPDFは、端末に画像として描く。SVGは欄の大きさに合わせて描き直すので、小さな図も拡大してぼやけない。透明な背景は白で埋め、中の文字はこのPCのフォント（fontconfigが日本語に選ぶもの）で描く。PDFは1画面に1ページで、ブラウザで開いた時と同じ見た目（図・画像・レイアウトごと）になる。ファイラーのプレビュー欄にも出る。PDFはプレビューでも`J` `K`かホイールでめくれ、`Enter`でそのページから全画面になる（閉じると全画面で見ていたページがプレビューに残る）。

| 操作 | キー |
|---|---|
| 次／前のページ | `j` `k`（`l` `h`、`Space` `d` `Enter`／`u`、`]]`／`[[`でも）。ホイールは1回の操作で1枚 |
| 最初／最後のページ | `gg`／`G` |
| nページ目へ | 数字に続けて`G`（`12G`など） |
| 文字で読む表示との切り替え（PDFとPowerPoint。HTMLはソースとの切り替え） | `i` |
| 閉じる | `q` |

描けるのは、Kitty方式かsixelで画像を受け取る端末（Ghostty・kitty・WezTerm・Windows Terminal・Ptyxisなど）。起動した時に端末へ問い合わせて自動で選び、ステータス行に出す。描けない端末では、画像はブロック文字で近似し、PDFは文字の表示から始まる。決め打ちしたい時は環境変数`FOLIO_GRAPHICS`に`kitty`・`sixel`・`halfblocks`のどれかを入れる。tmux・screenの中では端末へ問い合わせずブロック文字にする（問い合わせが外へ届かないと、起動直後のキーを横取りしてしまうため。tmuxの中で描くのは次の段階）。

文字で読む表示では、PDFから文字だけを抜き出す（図・画像・表の罫線は出ない）。PDFの行の折り返しを解いて端末の幅で折り返し直し、各ページの頭に「n / 全ページ」の見出しを置くので、`t`の目次と`]]` `[[`でページを渡れる。検索とドラッグでのコピーはこちらで使う。段組みの文書は段が混ざることがある。

マークダウンの中の画像（`![](図/a.png)`のように段落に画像だけを書いたもの）も、その場所に描く。パスはmdファイルのあるフォルダから辿る。元の大きさより広げず、本文の幅と画面の高さに収める。SVGも描く（大きさはSVGに書かれた幅・高さ）。文の途中の画像・見つからない画像・URLの画像は`[画像: 代替テキスト]`の文字で出す。

表示の大きさを決めたい時は、HTMLの`<img>`で書く（GitHubやVS Codeのプレビューでも同じ大きさになる書き方）。`<img src="図/a.png" width="640">`や`width="640px"`は画素、`width="50%"`は表示欄の幅に対する割合で、縦横比は保つ。`height`も書ける（画素だけ。幅と両方書けばその枠に収める）。指定があれば元の画像より大きくもするが、表示欄より大きい時は欄に収める。`src`の辿り方と`alt`の扱いは`![]()`と同じで、段落に`<img>`だけ（`<p align="center">`や`<a>`で包んでもよい）の時に描く。指定の無い画像の最大幅は設定の`view.image_max_width`で決める。

PDFはpopplerの`pdftotext`・`pdftoppm`・`pdfinfo`を呼ぶので、使うマシンに入れておく（Debian/Ubuntuなら`sudo apt install poppler-utils`）。PDF・PowerPoint・画像は`e`では開かない（ファイラーの`o`で外部アプリへ）。

PowerPoint（pptx・pptm・ppsx・ppsm・ppt・pps）は、LibreOfficeでPDFに変換してからPDFと同じに扱う。1画面に1スライドで、キー・プレビュー・`i`での文字の表示もPDFと同じ。使うマシンにLibreOfficeとpopplerを入れておく（Debian/Ubuntuなら`sudo apt install libreoffice-impress poppler-utils`）。変換を待つ間は知らせを出し、ファイラーでは裏で変換するので他の項目へ移れる。変換結果は`~/.cache/folio/slides`に自分だけが読める形で置き、元のファイルが変わるまで使い回す（最大50個・30日。フォルダごと消しても困らない）。非表示のスライドも出す。アニメーション・動画は再現せず、このPCに無いフォントは別のもので描くので改行の位置がずれることがある。パスワード付きのファイルは開けない。マクロは動かさない。

HTML（html・htm・xhtml）は、画面なしのGoogle Chrome（無ければChromium）で、幅1280pxのブラウザの画面に出した見た目を縦に続く1枚として撮り、ブラウザのようにスクロールして見せる（ページには区切らない。印刷用のCSSではなく画面用のCSSが効く）。表示欄の幅いっぱいに広げ、文字がぼやけないよう2倍の細かさで撮る。ファイラーのプレビューでも`J` `K`かホイールでスクロールでき、`Enter`でその位置から全画面になる。長いページは撮るのに時間がかかる（6万pxほどで10秒）。JavaScriptは既定で動かさない（設定の`view.html_javascript`で動かせる）。リンクはクリックできない。Chromeが無いマシンや、画像を描けない端末では、今までどおり色付きのソースを出す。撮った画像の置き場はPowerPointの変換結果と同じ。

| HTMLの操作 | キー |
|---|---|
| スクロール | `j` `k`（`↓` `↑`、`Ctrl-e` `Ctrl-y`、ホイール） |
| 半画面／1画面 | `d` `u`（`Ctrl-d` `Ctrl-u`）／`Space` `b`（`Ctrl-f` `Ctrl-b`） |
| 先頭／末尾 | `gg`／`G` |
| 拡大／縮小／元へ | `+`／`-`／`0`（ブラウザの拡大縮小と同じく、文字が大きくなって欄の幅で組み直す。25〜300%。撮り直すので少し待つ。folioを閉じるまでプレビューにも効く。`0`は起動した時の拡大率＝設定の`view.html_zoom`へ戻す） |
| 色付きのソースとの切り替え | `i` |
| ソースをエディタで開く | `e`（閉じると撮り直し、見ていた位置のまま） |
| 閉じる | `q` |

## ファイルを選んで読む（ファイラーの第一歩）

```bash
folio browse            # カレントから。左に一覧、右にプレビュー
folio browse ~/notes    # 開始ディレクトリを指定
```

| 操作 | キー |
|---|---|
| 一覧の移動 | `j` `k` `gg` `G`、半ページ`Ctrl-d` `Ctrl-u` |
| 親へ／ディレクトリに入る | `h`／`l` `Enter` |
| ファイルを読む | `Enter`でビューアーが全画面。`q`で一覧に戻る |
| vimで編集 | `e` |
| 新規作成 | `a`。名前を入力、末尾`/`でディレクトリ（`a/b/c.md`のように途中も作る）。既存名は拒む |
| 改名 | `r`。今の名前を編集。既存名への上書きは拒む |
| ごみ箱へ | `d`。`y`で実行。`~/.local/share/Trash`へ（XDG Trash。別ファイルシステムはコピーしてから消す） |
| コピー／移動 | `y`（コピー元）または`x`（移動元）で覚え、行き先で`p`。同名があれば`y/N`で聞いてから上書き。`Esc`で忘れる |
| 外部アプリで開く | `o`（`wslview`があればそれ、無ければ`xdg-open`。画像・PDF・PowerPointなど） |
| 隠しファイル／再読込 | `.`／`R` |
| プレビューのスクロール | `J` `K` |
| 終了 | `q` |

1MBを超えるファイルとUTF-8でないファイルはプレビューしない。複数選択・完全削除・undoはまだ無い。

マウスでも辿れる。

| 操作 | マウス |
|---|---|
| 選ぶ（右にプレビュー） | 一覧の項目をクリック |
| ディレクトリに入る／ファイルを全画面で読む | 一覧の項目をダブルクリック |
| 親へ | 一覧の上端のパスの行をクリック |
| パスをコピー | 一覧の項目を右クリックし、メニューの「絶対パス」「相対パス」「ファイル名」をクリック（`j` `k`と`Enter`でも選べる）。相対パスはgitリポジトリのルートから、リポジトリの外なら起動したフォルダから |
| プレビューに出ているフォルダの中身を開く | 項目を1回クリック。フォルダならその中へ入り、ファイルならそのフォルダへ移って全画面で読む |
| スクロール | ホイール（1回で5行）。ポインタが一覧の上なら一覧、プレビューの上ならプレビュー、全画面では本文が動く |
| 文字をコピー | ファイルのプレビューか全画面の本文をドラッグして選び、`Ctrl-c`でクリップボードへ。`Esc`で選択を解除。上下にはみ出すと送りながら広げる |

ドラッグで選ばれるのは文字のある所だけで、中央寄せの余白と行末の空白は入らない。コピーされるのは見た目どおりの本文（`#`や`**`は付かない）で、幅で折り返された行は1行につなぎ、段落や表・コードの行は改行のまま。`folio view`を単体で開いた時も同じ。選んでいない時の`Ctrl-c`は今までどおり終了。

**表の中はセル単位で選ぶ。** セルの中でドラッグを始めると、範囲はそのセルの矩形から外に出ない（下や右へ大きく引いてもよい）。他の列は巻き添えにならず、セルの中で折り返された行はつながって1行でコピーされる。罫線`│`の上で始めた時だけ、これまでどおり行をまたぐ選択になる。

クリップボードへは端末の機能（OSC 52）で送るので、Windows Terminalならそのまま使える。**Ptyxis・GNOME端末などVTE系の端末はOSC 52を受け取らない**ので、手元のデスクトップでは`wl-copy`（Wayland。`sudo apt install wl-clipboard`）か`xclip`・`xsel`（X11）があればそれにも渡す。無いままVTE系の端末でコピーすると、その旨がメッセージに出る。SSH先ではOSC 52だけが手元の端末へ届く。**tmuxの中では`~/.tmux.conf`に次の3行が要る**（無いとコードブロックの24ビット色が256色に落ち、コピーも手元の端末へ届かない）。

```
set -g default-terminal "tmux-256color"
set -as terminal-features ",xterm*:RGB"
set -g set-clipboard on
```

**GNU screen（4.09）の中では、コピーが手元の端末へ届かず、コードブロックの24ビット色も崩れる**（対応はバックログ）。screenの代わりに上の設定のtmuxを使うか、folioはscreenの外で開く。folioがマウスを受け取っている間、端末そのものの文字選択は**`Shift`を押しながらドラッグ**（`Alt`も足すと矩形）で使える。

### シェルから開く

日常の入口を`folio browse`にするには、シェルに関数を1つ置く（終了したディレクトリに移動する`--cwd-file`方式）。`.zshrc`や`.bashrc`に:

```bash
fb() { local tmp; tmp=$(mktemp); folio browse --cwd-file "$tmp" "$@"; local d; d=$(cat "$tmp"); rm -f "$tmp"; [ -n "$d" ] && cd "$d"; }
```

## vimの移動を練習する

```bash
folio practice                    # 内蔵の練習文で10問、1問10秒
folio practice --count 30 --time 6   # 長め・厳しめ
folio practice src/main.rs        # 好きなファイルで
folio practice --show             # 模範解答を見ながら打つ（初見の型向け）
folio practice --strict           # 厳格な判定（既定なので省略可）
folio practice --loose            # 緩い判定（違うキーを押しても続けられる）
folio practice --history          # 過去の点数と型ごとの弱点
```

vim風の画面の上に問題（「3単語先の頭へ」「対応する括弧へ」「『render』を検索して移動」…）が出る。既定は**厳格**で、模範解答（`5G`と`5gg`のような同等の別解を含む）と違うキーを押した時点で不正解になり、打ったキーと答えが出る。初見の型は`--show`で答えを見ながら打ち、覚えたら厳格で隠して打つ、慣れたら`--loose`で総合力、の3段階。`--loose`にすると違うキーを押しても続けられ、制限時間内にカーソルが目標に着けばクリア。クリア100点、模範解答より多い打鍵1つにつき10点減、不正解・時間切れ0点。出題は16種で、`h j k l`・`w b e`・`f t ; ,`・`0 ^ $`・`gg G`・`{ }`・`%`・`H M L`・`Ctrl-d/u/f/b`・`/ ? n N`・回数指定が使える。結果は`~/.local/share/folio/practice.jsonl`に残り、成績の悪い型が多めに出るようになる。`Ctrl-c`で中断（記録しない）。

## 設定

`~/.config/folio/config.toml`（`$XDG_CONFIG_HOME`があればその下）。無ければ既定で動き、書いた項目だけ上書きされる。以下は既定値。

```toml
[view]
max_width = 0       # 本文の折り返しの最大幅（桁）。0なら上限なしで端末の幅いっぱい（既定）。
                    # 値を入れると、広い端末ではその幅の列を中央に置き、余りを左右に配る
margin = 1          # 本文の左右の余白（桁）
image_max_width = "100%"  # マークダウンの中で大きさの指定が無い画像の最大幅。
                    # "70%"（表示欄の幅に対する割合）か"640px"（画素）。元の画像より広げはしない
html_javascript = false   # trueならHTMLの見た目を出す時にJavaScriptを動かす
html_zoom = 100     # HTMLの見た目の、起動した時の拡大率（%。25〜300）。+/-で変えられる

[browse]
show_hidden = false # trueなら起動した時から隠しファイル（.始まり）を一覧に出す。起動後は.キーで切り替え

[highlight]
theme = "base16-ocean.dark"   # コードブロックの配色（syntectのテーマ名）

[colors]            # 色名（red, lightblue, darkgray…）、256色の番号（"236"）、"#rrggbb"
heading = ["yellow", "cyan", "green", "magenta", "white", "white"]   # 見出しレベル1〜6
code_block_bg = "236"
inline_code_fg = "216"
inline_code_bg = "236"
link = "blue"
quote_bar = "darkgray"
quote_text = "250"
bullet = "cyan"
rule = "darkgray"
table_border = "darkgray"
url = "darkgray"        # Uキーで表示するURL
```

## 状態

P1（ビューアー・vim往復）、P2（目次・検索・表・設定）、P3（テキスト・ソースコード・CSV/TSV）、P4（vimの移動の練習モード）、P5（`folio browse`: 一覧・移動・プレビュー）、P6（作成・改名・ごみ箱）、P7（コピー・移動・外部アプリ）、P8（マウス操作: クリック・ホイール・ドラッグでコピー・右クリックでパス）まで完了。P9（画像を描く: 画像ファイルとPDFの見た目）、P10（マークダウンの中の画像）、P11（SVGを描く）まで完了。P12（PowerPointの見た目を出す）も完了。P13（HTMLの見た目を出す）も完了。日常の入口はfolioへ。

## 開発

```bash
cargo run -- view path/to/file.md
cargo test
cargo fmt && cargo clippy -- -D warnings
```

画面の動作確認は`scripts/tuidrive.py`で、tmuxの中でfolioを動かし、キーとマウスを送って画面とクリップボードを読む（座標は「桁 行」、1始まり）。

```bash
scripts/tuidrive.py start --size 140x24 -- target/debug/folio browse src
scripts/tuidrive.py click $(scripts/tuidrive.py find select.rs) --right   # 右クリック
scripts/tuidrive.py click $(scripts/tuidrive.py find 相対パス)            # メニューの行
scripts/tuidrive.py clipboard          # OSC 52で送られた文字 → src/select.rs
scripts/tuidrive.py drag 20 4 90 6     # ドラッグ。wheel down 50 5 / key j Enter C-c / type abc
scripts/tuidrive.py screen --reversed  # 反転している範囲。alive で動作中か
scripts/tuidrive.py stop
python3 -m unittest discover -s scripts   # スクリプト自体のテスト
```
