[English](README.md) · [한국어](README.ko.md) · **日本語**

# desk lab

desk lab は、自分の PC で AI コーディングエージェントを動かす研究用のデスクです。PC やスマートフォンの
ブラウザからエージェントと会話します。エージェントはその PC のプロジェクトフォルダで作業します。

ターミナルや設定ファイルを扱いたくない研究者のために作りました。初回設定画面で、エージェント、
スマートフォンからの接続、プロジェクトフォルダをボタンでつなぎます。

プログラムとデータフォルダの名前は `labdesk` です。

> **Preview.** 初期版です。Windows 版は毎日使われています。macOS 版と Linux 版はリリースごとに単体テストを
> 通りますが、実際に使われた例はまだ少ないです。

## できること

- **エージェント**: Claude Code、Codex、pi。どれも自分の PC で、自分のログインで動きます
  （[エージェントと利用規約](#エージェントと利用規約)を参照）。
- **セッション**: 複数の会話を同時に、会話ごとに 1 つのプロジェクトフォルダ。ファイルをアップロードし、
  エージェントが作ったファイルを見て、過去のセッションに戻れます。
- **スマートフォン接続**: [Tailscale](https://tailscale.com) で同じセッションをスマートフォンから開きます。
  インターネットにポートを開きません。
- **ターンレビュー**: 別のモデルがエージェントの答えを確認し、見つけたことを表示できます。
- **ゴールループ**: ゴールを渡すと、完了するか予算を使い切るまでエージェントが段階的に作業します。
- **PowerPoint**: アプリ内でスライドを表示し、クリックやドラッグでエージェントに直してほしい箇所を選びます。
- **レポート**: セッションを HTML や Markdown で書き出します。
- **アップデート**: 新しいリリースが出ると知らせ、ボタン 1 つで自分自身を更新します。
- **追加機能（設定するまでオフ）**: 研究 wiki、PC の外のフォルダへのバックアップ（OneDrive、Dropbox、
  USB ディスク、NAS）、説明動画。

画面は英語と韓国語です（日本語の画面は次の版で予定。ボタン名はこの README では英語で書きます）。ブラウザの言語に従い、設定で変えられます。
エージェントは、送ったメッセージの言語で答えます。

## インストール

### Windows

1. [最新リリース](../../releases/latest)から `labdesk-windows-x86_64.zip` をダウンロードします。
2. 自分のフォルダに展開します。例: `C:\desklab`。
3. `labdesk.exe` をダブルクリックします。ブラウザに初回設定画面が開きます。
4. 初回設定画面で次を行います。
   1. エージェントをつなぎます。PC にない場合は **Install** を押し、開いたウィンドウでログインします。
   2. スマートフォン接続をオンにします（任意）。Tailscale をインストールしてログインし、
      **Turn on phone access** を押して、スマートフォンで QR コードを読み取ります。
   3. プロジェクトフォルダを追加します。
   4. desk lab を常に動かすには **Start labdesk when you sign in to the PC** をオンにします。
      スマートフォンから使うにはオンにしておく必要があります。

初回設定画面は ⚙ 設定の **Show setup screen again** で再び開けます。

### macOS と Linux（preview）

1. [最新リリース](../../releases/latest)から自分のシステム用の zip をダウンロードします
   （Apple silicon は `labdesk-macos-aarch64.zip`、Linux は `labdesk-linux-x86_64.zip`）。
2. 展開し、そのフォルダのターミナルで `./labdesk` を実行します。
3. Windows と同じく初回設定画面に従います。

プログラムには署名がありません。macOS が実行を止めた場合は、そのフォルダで
`xattr -d com.apple.quarantine labdesk*` を一度実行します。

### ソースからビルド

[Rust](https://www.rust-lang.org/tools/install)（stable、edition 2024）が必要です。

```sh
cargo build --release
./target/release/labdesk        # Windows: target\release\labdesk.exe
```

コマンドラインのオプションは `labdesk --help` で確認します。

## データの場所

- アプリのデータ（セッション、設定、ログ）: Windows は `%USERPROFILE%\.labdesk`、macOS と Linux は
  `~/.local/share/labdesk`。
- 新しいプロジェクト: 他のフォルダを追加しない限り `ドキュメント\labdesk`（または `~/labdesk-projects`）。

desk lab は `127.0.0.1` だけで待ち受けます。入り口は 2 つです。

- PC から: この PC でだけ使えるキー（初回設定画面はこのキーで開きます）。
- 他の機器から: `tailscale serve` を通した自分の Tailscale ログイン。

desk lab は開発者に何も送りません。数時間ごとに GitHub に新しいリリースがあるかだけを確認します。
エージェントは自分のログインでそれぞれのサービスと通信します。

## エージェントと利用規約

desk lab は、自分でインストールしたエージェントのプログラムを起動します。ログイン情報を読んだり、
保存したり、渡したりしません。各エージェントは公式のログイン方法を使います。例: Claude Code は
`claude auth login`、Codex は `codex login`。desk lab は Claude Code を改変せず、そのまま実行します。

**各サービスの利用規約を守るのは利用者の責任です。**

pi のインストールボタンは ChatGPT ログインか API キーを案内します。Claude のサブスクリプションでの
ログインは案内しません。

## ライセンス

[MIT](LICENSE)。desk lab を使い、改変し、共有できます。自分のプロジェクトに組み込むこともできます。

desk lab には、他のプロジェクトのコードとフォントがそれぞれのライセンスで含まれています。
[THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) を参照してください。
