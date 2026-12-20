# Rust-FSKit

[設計書 v1.0](docs/Rust-FSKit-Architecture.md) に沿った読み取り専用の評価実装です。RustがSQLite参照ボリュームを開き、macOS 27ではSwift製FSKit拡張、Linuxではlibfuse3から同じC ABIを呼びます。移植元のドライバやディスク形式は未指定です。実データの変換は行いません。

## マウントせずに試す

Rust 1.89以降、Cコンパイラ、ローカルの書き込み可能な作業領域を使います。リポジトリ直下で実行してください。

```sh
cargo build --locked
target/debug/backend-reference demo target/hello-volume
target/debug/backend-reference check target/hello-volume
target/debug/backend-reference cat target/hello-volume hello.txt
```

最後に `Hello from Rust-FSKit!` と改行が出力されます。`demo` は新規ディレクトリだけを作成します。同じ場所で再実行すると `Busy` になります。作成済みの場合は `check` と `cat` を使ってください。`cat` のパスはボリューム内の相対パスです。

- 評価対象はローカルの専用ディレクトリ（所有者本人、モード0700）に置いた `volume.sqlite` です。設計付録と同じ [DDL](reference/schema.sql) を使います。
- 閲覧時はディレクトリを排他ロックします。読み取り専用の不変スナップショットとして開くため、別のアプリでの同時編集やファイルの差し替えは対象外です。ロックは協調型です。NAS、同期フォルダ、実運用中のDBは使用しないでください。
- WAL・SHM・ジャーナルが残っているときは接続を拒否します。補助ファイルは削除せず、書き込み元を停止して整合した複製で復旧してください。自動復旧・移行は行いません。
- 参照形式は物理ブロック配置を提供しないため、通常I/Oに固定しています。直接転送の適用条件は [routing.rs](crates/fs-core/src/routing.rs) で検査します。性能や電源断耐性は未測定です。

## macOS 27 / Apple Silicon

Xcode 27、XcodeGen、Rustを使用します。検証ホストはAppKitのメニューバーアプリです。英語、日本語、简体中文のメニューを収録しています。

```sh
make test-mac
make mac-build
```

`make mac-build` は [project.yml](macos/project.yml) からXcodeプロジェクトを再生成し、署名なしでアプリと拡張の組み込みを検査します。出力先は `target/Xcode/Build/Products/Debug/RustFSKit.app` です。設定変更は生成元に保存してください。

### 署名済み実機での確認手順

1. `make mac-project` で生成した `macos/RustFSKit.xcodeproj` を開きます。共通の `RUSTFS_BUNDLE` を利用可能な固有のIDに変更し、両ターゲットに開発チームを指定します。拡張IDには自動で `.module` が付きます。
2. ホストの `com.apple.developer.fskit.mount` と拡張の `com.apple.developer.fskit.fsmodule` を利用できるプロファイルで署名します。XcodeからRustFSKitを起動し、システム設定で拡張を有効にします。
3. メニューバーのドライブアイコンから「読み取り専用でマウント…」を選び、作成した専用ディレクトリを指定します。FSKitから返ったマウント先をFinderで開きます。パスを決め打ちしません。
4. `hello.txt` のプレビューとコピーを確認します。ホストを終了し、再度ファイルを読めることを確認してFinderで取り出します。ホスト起動中はメニューからも取り出しを要求できます。試作ホストは再起動前の接続を一覧に復元しません。
5. 上記を繰り返して設計書のA01を検証し、二重接続、権限不足、スリープ復帰も確認します。署名なしのビルドやプロセス内テストだけでは合格にできません。

[FSVolume.Handler](https://developer.apple.com/documentation/fskit/fsvolume/handler) および [FSClient](https://developer.apple.com/documentation/fskit/fsclient) を使用しています。拡張はSwiftから静的リンクしたRustを呼び出し、管理ホストにファイル内容を渡しません。

## Linux

Rust、Cコンパイラ、pkg-config、libfuse3-dev、fuse3が必要です。`/dev/fuse` が使用可能な環境で、一般ユーザーとして次を実行します。マウント先には新しい空ディレクトリを使用してください。

```sh
make linux
target/release/backend-reference demo target/linux-volume
mkdir -m 700 target/linux-mount
target/release/rustfs target/linux-volume target/linux-mount
```

前面で動作するため、別のターミナルから確認します。

```sh
cat target/linux-mount/hello.txt
fusermount3 -u target/linux-mount
```

`make linux-test` はDocker内でRust、C ABI、libfuse3のプロトコル試験を実行します。マウント権限やデバイスの追加は不要です。実装はシングルスレッド、通常のreaddir、読み取り専用です。

## 構成と検証

| 場所 | 内容 |
|---|---|
| [fs-core](crates/fs-core/src/lib.rs) | ボリューム単位のセッション、世代、名前、参照、範囲検査、同期 |
| [backend-reference](crates/backend-reference/src/lib.rs) | SQLite、整合性検査、索引による分割列挙、64 KiB単位のチャンクと穴の読み取り |
| [fs-ffi](crates/fs-ffi/src/lib.rs) / [ヘッダー](include/fs_core.h) | ABI 1.0の関数と、1.1で追加したボリュームID、表示名・属性、一覧取得 |
| [Extension](macos/Extension/Volume27.swift) / [Host](macos/Host/MountController.swift) | FSItem管理、読み取り、マウント要求と取り出し |
| [adapter-fuse3](crates/adapter-fuse3/main.c) | Linuxのコールバック、inodeとopen参照、エラー変換 |
| [試験](crates/backend-reference/tests/snapshot.rs) / [結合試験](tests) | 10万件の列挙、4 GiB超の疎ファイル、別プロセスとの排他、異常入力、Swift・C・libfuse3経路 |

`make test` はRustの書式・Clippy・試験、DDL一致、設計付録のPythonモデルを検査します。Pythonモデルの更新・障害注入テストはRustの書き込み機能を検証するものではありません。開発状況は [ロードマップ](docs/ROADMAP.md) に記載しています。
