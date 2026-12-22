# K-tune

軽量・省メモリな非公式 YouTube Music デスクトップクライアント（Windows / Linux）。
**Rust + Slint + libmpv** で構成し、WebView は使いません。

- YouTube Music アカウントでログイン（ブラウザでログイン / ブラウザから取り込み / Cookie 貼り付け）、複数アカウントの追加・切り替え（右上にアカウントのアイコンを表示）
- 左メニュー：ホーム（おすすめ）／検索／ライブラリ、その下に最近再生したプレイリスト（ピン留めしたものが先頭）。左上の ☰ でアイコンだけの表示に折りたためます
- プレイリスト：再生・シャッフル再生・ピン留め、︙メニューから「次に再生」「再生キューに追加」「再生キューに追加（シャッフル）」
  - 曲の並べ方：デフォルト（YouTube Music の順）／逆順／タイトル／アーティスト／アルバム／短い順／長い順
  - 自分のプレイリストの編集（YouTube Music にも反映）：ライブラリの「＋」で新規作成（非公開）、曲の︙ →「プレイリストに追加」「このプレイリストから削除」、プレイリストの︙ →「並び替え」（ドラッグで並べ替え）「プレイリストを削除」（確認あり）
- 曲ごとの︙メニュー：次に再生／再生キューに追加／ダウンロード／曲の情報／プレイリストに追加／アーティストの曲を見る
- アーティストの曲：再生中の曲のアーティスト名（プレイヤーバー・再生中の画面）か、曲の︙メニューの「アーティストの曲を見る」から、そのアーティストの画面を開きます。人気曲、アルバム、シングルと EP、動画、プレイリスト、おすすめのアーティストなどを YouTube Music と同じ順に表示し、「すべて表示」で残りも見られます。複数のアーティストの曲では、どのアーティストかを選びます。曲の一覧がない個人のチャンネルでは、チャンネルのページに載っている動画（10 本ほど）とプレイリストを表示します
- 曲をクリックすると再生キューを作り直して再生。プレイリストでは全体をキューに入れてその曲から、検索結果ではその曲と続きを再生
- 再生中の画面（プレイヤーバーをクリック）：ジャケット・タイトル・アーティスト、詳細、歌詞、右側に再生キュー・歌詞・コメント・詳細
  - 詳細：曲の情報（再生回数を含む）、歌詞の提供元、ストリームの形式（コーデック・ビットレート）、音量の正規化（曲のラウドネスと補正量）、一定化の強さ、イコライザーなど
- 再生キュー：ドラッグで並び替え、削除、重複の削除、シャッフル、すべて削除（確認あり）、1 曲リピート、キュー終了後の動作（停止／キューを繰り返す／おすすめの曲を続けて再生）。自動で追加されたおすすめの曲は仕切りの下に表示
- 設定（右上のアカウントボタン → 設定）
  - 言語：日本語／English／العربية（アラビア語）／Esperanto（既定は Windows・Linux の表示言語に従う）。切り替えるとその場で反映され、ホームのおすすめなど YouTube から取得する文言もその言語になります（YouTube にエスペラントはないため、エスペラントのときは英語）。アラビア語は文字を右から左に表示しますが、画面の配置は左右反転しません
  - 曲ごとの音量をそろえる（ノーマライズ。YouTube Music のラウドネス値を使うため、ログイン時のみ）
  - 曲の中の音量を一定にする（強さをスライダーで調整）
  - 音質（高／標準／低）、モノラル再生、再生デバイス、10 バンドのイコライザー
  - 曲の取得元と優先順位：YouTube Music の公式音源／YouTube の MV の音声／アドオン（下記）。上から順に試し、最初に取得できたものを再生します。MV しかない曲で公式音源を選ぶと対応する曲を、曲で MV を選ぶと対応する MV を検索します。インスト・ライブ・カバーなどの別バージョンや長さが大きく違うものは選ばず、見つからなければ元の音源のまま再生します
  - 登録されている音源をそのまま流す：オンにすると、上の優先順位とアドオンを使わず、プレイリストなどに登録されている曲・動画そのものを再生します（既定はオフ）
  - 歌詞の取得元と優先順位：LRCLIB／YouTube Music／lrc.red／KuGou。「同期歌詞を優先する」がオンなら、上位にテキストの歌詞しかないとき下位の同期歌詞を使います
- 長い曲名は、表示しきれないときだけ自動で横にスクロールします（プレイヤーバー・再生中の画面・ミニプレイヤー）
- 同期歌詞（LRC）は再生位置に合わせて現在の行を強調し、自動でスクロールします。行をクリックするとその位置へ移動します。歌詞を開くと、今の行までスクロールした状態で表示します
- ジャケットは切り抜かず、縦横比を保ったまま全体を表示します（MV のサムネイルは 16:9）。再生キューは再生中の曲が一番上に来るようにスクロールします
- 横長の画面では、プレイヤーバーに再生デバイスの切り替えボタンを常に表示。縦長の画面では「歌詞」「再生キュー」をジャケットの位置に表示します
- ミニプレイヤー（ピクチャーインピクチャー）：プレイヤーバーのボタンで、常に手前に表示される小さなウィンドウを開きます。タイトルバーのない小さなウィンドウで、背景をドラッグして移動、右下の角で大きさを変更できます。正方形に近い大きさにするとジャケットを大きく表示します。文字やボタンはウィンドウの大きさに合わせて拡大・縮小し、はみ出しません。「K-tune を開く」ボタンでメインウィンドウに戻るとミニプレイヤーは閉じます。位置と大きさは記憶し、次に開いたときも同じ場所に表示します
- Discord に再生中の曲を表示（Rich Presence。設定でオフにできます）。MV の「アーティスト「曲名」Official Music Video」のようなタイトルは曲名だけにして表示し、「YouTube Music で聴く」「GitHub」ボタンを付けます。5 分以上一時停止すると表示を消し、再生を再開すると戻ります
- Windows：× で閉じると通知領域（トレイ）に格納され、再生を続けます。トレイアイコンの右クリックで再生操作・ミニプレイヤー・終了
- 次の曲のストリームを先読みし、曲間の待ち時間をほぼなくす（ギャップレス）
- ウィンドウの形に合わせてレイアウトを切り替え
  - 横長：サイドバー＋ページ＋下部プレイヤーバー（幅 900px 未満でコンパクト表示）
  - 縦長（高さ ≥ 幅×1.2、または幅 560px 未満）：スマホ風の画面（下部ナビ、ミニプレイヤー → フルプレイヤー。下部の「詳細」「コメント」「再生デバイス」「歌詞」「再生キュー」）

メモリ使用量の目安（Windows、Private Bytes）：起動直後 約30MB、再生中 約50〜55MB。

ダウンロードした曲は `ミュージック\K-tune` に元の形式（m4a / webm）のまま保存します。コメントは YouTube から直接取得します（失敗したときだけ yt-dlp を使います）。

## 必要なもの

| 用途 | Windows | Linux |
|---|---|---|
| ビルド | Rust (MSVC) + Visual Studio Build Tools | Rust, `pkg-config`, `libfontconfig-dev`, `libxkbcommon-dev` など |
| 再生 | `libmpv-2.dll`（`lib/` に配置） | `libmpv2`（パッケージマネージャーで導入） |
| ストリーム解決 | yt-dlp（`lib/yt-dlp/` の onedir 版を推奨） | `yt-dlp`（PATH 上） |
| yt-dlp の JS 実行 | Deno（`winget install DenoLand.Deno`） | Deno |

Windows では次のスクリプトで `lib/` にまとめて取得できます。

```powershell
powershell -ExecutionPolicy Bypass -File scripts\setup-windows.ps1
```

> yt-dlp は単一 exe 版だと起動のたびに自己展開するため、URL の解決に約 8 秒かかります。onedir 版なら約 3 秒です。

## ビルド・実行

```powershell
cargo run --release
```

配布するときは `k-tune.exe` と同じ場所に `lib/`（`libmpv-2.dll` と `yt-dlp/`）を置きます。
探索順は、exe と同じ場所 → `exe/lib` →（デバッグビルドのみ）リポジトリの `lib/` → OS の既定パスです。

Windows の zip とインストーラー（MSI）は次のスクリプトで `target/windows/` に作れます（MSI には WiX Toolset 5 と Util 拡張が必要：`dotnet tool install --global wix --version 5.0.2` と `wix extension add -g WixToolset.Util.wixext/5.0.2`）。

```powershell
cargo build --release
powershell -ExecutionPolicy Bypass -File scripts\package-windows.ps1
```

## ログイン

1. **ブラウザでログイン**（おすすめ）：K-tune 専用の使い捨てプロフィールで Chrome / Edge / Brave（Linux は Chrome / Chromium など）を開きます。複数入っているときは、ボタンの右で使うブラウザを選べます（選んだものは保存されます）。いつも通り Google アカウントでログインすると、ログイン中のブラウザには接続しません（Google が自動操作と判定してログインを拒否するため）。YouTube Music の画面になったらブラウザを閉じ、同じプロフィールをヘッドレスで開き直して DevTools プロトコルで youtube.com の Cookie だけを取り込み、プロフィールを削除します。普段のブラウザには影響しません。Windows 版 Chrome はログインを PC の TPM に結びつけ（DBSC）、取り出した Cookie が数時間で使えなくなるため、このプロフィールでだけ DBSC をオフにしています。
2. **ブラウザから取り込む**：yt-dlp の `--cookies-from-browser` を使います。Firefox なら確実に動きます。Chrome / Edge は App-Bound Encryption により失敗することがあり、取り込めても DBSC により数時間でログインが切れることがあります。
3. **Cookie を貼り付け**：ブラウザで music.youtube.com を開き、F12 → ネットワーク → `browse` リクエスト → リクエストヘッダーの `cookie` の値を貼り付けます。cookies.txt（Netscape 形式）も使えます。

保存されるのは youtube.com ドメインの Cookie だけです。保存先はアカウントごとに `%APPDATA%\K-tune\accounts\<id>.txt`（Linux は `~/.config/K-tune/accounts/<id>.txt`、権限 600）。
ログアウト／アカウントの削除でファイルを削除します。**この Cookie ファイルはアカウントへのアクセス権そのものなので、他人に渡さないでください。**
設定と最近再生したプレイリストは同じフォルダの `state.json` に保存します。

## アドオン（曲の取得元）

`%APPDATA%\K-tune\addons\`（Linux は `~/.config/K-tune/addons/`）に JSON ファイルを置くと、設定の「曲の取得元」に追加されます（最初はオフ）。設定画面の「フォルダを開く」で開けます。

```json
{ "name": "My add-on", "command": "myaddon.exe", "args": ["--resolve"] }
```

`command` は addons フォルダからの相対パスでも構いません。K-tune は曲ごとにコマンドを起動し、標準入力に 1 行の JSON を書き、標準出力の JSON を読みます（制限時間 30 秒）。

```text
入力: {"videoId": "...", "title": "...", "artist": "...", "album": "...", "duration": 296.0, "quality": "high" | "standard" | "low"}
出力: {"url": "https://...", "userAgent": "（省略可）"}   または   {"error": "メッセージ"}
```

`url` には mpv が開けるもの（http(s) の URL、ローカルファイルなど）を返します。失敗したときは次の取得元が使われます。

## 構成

```
src/main.rs      UI 状態・再生キュー・音声設定（mpv の af / volume-gain）・mpv イベント処理
src/ytm.rs       InnerTube (WEB_REMIX) クライアント：アカウント・ライブラリ・ホーム・プレイリスト・検索・ラジオ・歌詞・ラウドネス
src/auth.rs      Cookie の解析/保存、SAPISIDHASH 用の値
src/weblogin.rs  ブラウザでログイン（使い捨てプロフィール + DevTools で Cookie を取得）
src/store.rs     アカウント一覧・設定・最近再生/ピン留めの保存
src/resolver.rs  取得元の優先順位に従って曲 → 直接ストリーム URL（yt-dlp・アドオン。先読み・キャッシュ・URL が有効になるまで待機）
src/mpv.rs       libmpv を実行時に読み込む最小バインディング（インポートライブラリ不要）
src/thumbs.rs    サムネイル取得・縮小（表示中の行のみ、最大 300 枚を保持）
src/worker.rs    API スレッド、ログイン処理、コメント取得・ダウンロード
src/lyrics.rs    歌詞の取得（LRCLIB / YouTube Music / lrc.red / KuGou）と LRC の解析
src/addons.rs    曲の取得元アドオンの読み込みと実行
src/presence.rs  Discord Rich Presence（ローカル IPC、専用スレッド）
src/tray.rs      Windows の通知領域アイコン
ui/app.slint     UI（横長／縦長の 2 レイアウト、ミニプレイヤー）。文言は日本語で書き、@tr() で翻訳
translations/    UI の翻訳（translations/<en|ar|eo>/LC_MESSAGES/k-tune.po。ビルド時に埋め込み）
src/i18n.rs      言語の設定と、Rust 側の文言用 tr!("日本語", "English", "العربية", "Esperanto") マクロ
assets/          アイコン（icon.svg から icon.png / icon.ico / tray.png を生成）
```

再生の流れ：アプリ側でキューを持ち、mpv のプレイリストには「現在の曲」と「解決済みの次の曲」だけを入れます。
mpv の ytdl_hook は使いません。省メモリのため、Slint は既定でソフトウェアレンダラーを使います（`SLINT_BACKEND` で変更可能）。

## 開発

```powershell
cargo test                      # ユニットテスト
cargo test -- --ignored         # 実ネットワークを使うテスト（検索・プレイリスト・ホーム・ラジオ・歌詞・yt-dlp→mpv 再生と音声フィルター）
$env:KTUNE_DEMO=1; cargo run    # デバッグビルド限定：ログインを飛ばし、公開プレイリストで UI と再生を確認
```

## ダウンロード

[Releases](https://github.com/virtual-ict-lab/K-tune2-pc/releases) から取得します。インストール手順は各リリースに書いてあります。

- Windows (x64): インストーラー `K-tune-<version>-windows-x64.msi`（ユーザー単位・管理者権限不要・スタートメニューに登録）か、ポータブル版 `K-tune-<version>-windows-x64.zip`（展開して `k-tune.exe` を実行）。libmpv と yt-dlp は同梱、Deno は別途インストール（`winget install DenoLand.Deno`）
- macOS 12 以降: `K-tune-<version>-macos-arm64.dmg`（Apple シリコン）/ `-x86_64.dmg`（Intel）。libmpv・yt-dlp・Deno を同梱。署名・公証していないため、初回に `xattr -dr com.apple.quarantine /Applications/K-tune.app` が必要
- Linux (x86_64): `K-tune-<version>-linux-x86_64.tar.gz`。yt-dlp は同梱、libmpv（`libmpv.so.2`）と Deno は別途インストール

## リリースの作り方

作業は `main` 以外のブランチで行い、`main` にマージします。GitHub Actions は `main` へのマージのときだけ動きます（ほかのブランチやプルリクエストではビルドしません。必要なら Actions の「Run workflow」で手動ビルド）。
`main` にマージすると GitHub Actions（`.github/workflows/release.yml`）が 3 つの OS 向けにビルドし、`Cargo.toml` の version で `v<version>` のリリースを公開します。
同じ version のリリースがすでにあるときはビルドだけで、公開はしません。リリースノートは `release-notes/v<version>.md` に書きます（[release-notes/README.md](release-notes/README.md)）。

## ライセンス

K-tune は GNU General Public License v3.0（GPL-3.0）です（[LICENSE](LICENSE)）。同梱しているライブラリ（libmpv、yt-dlp、Slint）のライセンスは [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md) を参照してください。

UI は [Slint](https://slint.dev) で作っています（GPL-3.0 で利用）。

[![Made with Slint](https://raw.githubusercontent.com/slint-ui/slint/master/logo/MadeWithSlint-logo-dark.svg)](https://slint.dev)

## 注意

非公式クライアントであり、YouTube / Google とは関係ありません。YouTube の仕様変更で動かなくなることがあります（yt-dlp はこまめに更新してください）。
利用は YouTube の利用規約を理解したうえで、自己責任でお願いします。
