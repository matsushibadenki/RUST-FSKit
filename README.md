# Rust-FSKit

[設計書 v1.0](docs/Rust-FSKit-Architecture.md) に沿った評価実装です。既定のマウントは読み取り専用です。参照ボリュームはCLIで編集でき、検証用の読み書きマウントも選択できます。RustがSQLite参照ボリュームを開き、macOS 27ではSwift製FSKit拡張、Linuxではlibfuse3から同じC ABIを呼びます。移植元のドライバやディスク形式は未指定です。実データの変換は行いません。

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
- WAL・SHM・ジャーナルが残っているときは接続を拒否します。補助ファイルは削除せず、書き込み元を停止して整合した複製で復旧してください。読み取り専用で開く処理は自動復旧や形式更新を行いません。
- 参照形式は物理ブロック配置を提供しないため、通常I/Oに固定しています。直接転送の適用条件は [routing.rs](crates/fs-core/src/routing.rs) で検査します。性能や電源断耐性は未測定です。

## 参照ボリュームの読み書き

マウントを取り出してから、CLIで評価用ボリュームを編集します。パスはボリューム内の相対パスです。

```sh
target/debug/backend-reference mkdir target/hello-volume notes
printf 'Hello!\n' | target/debug/backend-reference put target/hello-volume notes/message.txt
target/debug/backend-reference cat target/hello-volume notes/message.txt
```

- `put DIRECTORY PATH < INPUT` はファイルを作成するか、既存ファイルの内容全体を置き換えます。既存ファイルのIDと拡張属性を保持します。
- `write DIRECTORY PATH OFFSET < INPUT` は指定位置から最大1 MiBを書き込みます。`truncate DIRECTORY PATH SIZE` で長さを変更できます。オフセットと長さの単位はバイトです。
- `mv DIRECTORY SOURCE DESTINATION` で名前や場所を変更できます。既存の宛先を置き換える場合は末尾に `--replace` を指定します。`rm` はファイル、`rmdir` は空のディレクトリを削除します。
- 各変更は排他ロック下のSQLiteトランザクションで確定します。書き込み接続ではWALと `synchronous=FULL` を使い、CLI終了時にチェックポイントを行います。チェックポイントだけが失敗した場合は、編集を再実行せず `sync DIRECTORY` を実行してください。異常終了後も `sync` で参照ボリュームのWALを検証して再開できます。 [SQLite WAL](https://www.sqlite.org/wal.html)
- 名前変更・削除の前に開いたハンドルからは、以前と同じファイルを読み書きできます。マウント中の参照ボリュームをCLIから同時に編集することはできません。

### 比較用データの一括取り込み

```sh
target/debug/backend-reference import target/hello-volume ./fixture notes/capture
```

`import DIRECTORY SOURCE_DIRECTORY DESTINATION` は、取り出し済みの参照ボリュームにローカルディレクトリを取り込みます。ボリューム内の宛先には新しい相対パスを指定します。親ディレクトリは事前に作成してください。

通常ファイルとディレクトリの表示名、内容、権限ビット、atime・mtime、対応する拡張属性をコピーします。疎ファイルの長さを保持し、ゼロだけのチャンクは格納しません。シンボリックリンク、特殊ファイル、正規化後の名前の衝突、既存の宛先を検出すると取り込み全体を取り消します。所有者、ACL、ハードリンクの共有関係は取り込み対象外です。取り込み中は元データへの更新を止めてください。

### 書き出しと往復検証

```sh
target/debug/backend-reference export target/hello-volume notes/capture target/exported-fixture
target/debug/backend-reference demo target/roundtrip-volume
target/debug/backend-reference mkdir target/roundtrip-volume notes
target/debug/backend-reference import target/roundtrip-volume target/exported-fixture notes/capture
target/debug/backend-reference diff target/hello-volume target/roundtrip-volume --metadata --path notes/capture
```

`export DIRECTORY PATH DESTINATION_DIRECTORY` は、取り出し済みの参照ボリュームから、ホスト上の新規ディレクトリへ書き出します。`PATH` に `.` を指定するとボリューム全体を書き出します。出力先の親ディレクトリは事前に作成してください。

書き出しは疎ファイルの論理サイズと内容、ファイルとディレクトリの権限ビット、ナノ秒精度のatime・mtime、対応する拡張属性を保持します。所有者とACLは対象外です。書き出し先で名前が衝突したり時刻の精度を保持できなかったりした場合は失敗し、既存の宛先は置き換えません。再取り込みで元のatimeを比較する場合は、間に書き出したファイルやディレクトリの内容を読み出さずに実行してください。

拡張属性はLinuxの `user.*` と、macOSで[対応する属性名](#拡張属性)を転送します。空の値とバイナリ値をそのまま保持します。取り込み時は対応する名前だけを読み取り、書き出し先で転送対象の属性を設定できない場合はディレクトリの公開を中止します。1属性の値と1項目の属性名一覧の上限は各64 KiBです。

### 参照ボリュームの差分

```sh
target/debug/backend-reference diff target/before-volume target/after-volume
target/debug/backend-reference diff target/before-volume target/after-volume --metadata
```

両方のボリュームを取り出してから実行します。階層、表示名、項目種別、ファイル長と内容を読み取り専用で照合します。同じ長さのファイルで内容が異なる場合、最初に異なるバイトのオフセットを0始まりで出力します。片側にだけあるディレクトリは、そのディレクトリのパスを報告します。`--metadata` は権限、ナノ秒精度のatime・mtime、通常の拡張属性の名前と値も比較します。

`--path PATH` で両方のボリュームにある同じ相対パスのディレクトリを比較できます。`--metadata` を組み合わせると、そのディレクトリ自体の属性も照合します。差分のパスは指定ディレクトリを起点に表示します。

差分は種類、引用・エスケープ済みのパス、詳細の順にタブ区切りで出力します。終了コードは一致が `0`、差分ありが `1`、比較失敗が `2` です。

### 期限とキャンセル

`import`・`export`・`diff` の末尾に `--timeout-ms 30000` を指定すると、ボリュームを開く前から30秒の期限を計ります。`Ctrl-C`（`SIGINT`）と `SIGTERM` でも中断できます。期限超過は終了コード `124`、シグナルによるキャンセルは `130` です。

中断時は `import` のトランザクションを取り消し、`export` の一時出力を削除してからボリュームのロックを解放します。コミットや公開の直前まで中断を受け付け、開始済みの確定処理と後片付けは完了を優先します。待機中のOS呼び出しが戻るまで、中断に時間がかかる場合があります。`diff` の差分は順次出力されるため、出力を完全な比較結果として扱うには正常終了コード `0` または `1` を確認してください。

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
4. `hello.txt` のプレビューとコピーを確認します。ホストを終了し、終了後もファイルを読めることを確認します。macOSを起動したままホストを再起動し、メニューに「Finderで表示」と「取り出す」が復元されることを確認して取り出します。
5. 上記を繰り返して設計書のA01を検証し、二重接続、権限不足、スリープ復帰も確認します。署名なしのビルドやプロセス内テストだけでは合格にできません。

[FSVolume.Handler](https://developer.apple.com/documentation/fskit/fsvolume/handler) および [FSClient](https://developer.apple.com/documentation/fskit/fsclient) を使用しています。拡張はSwiftから静的リンクしたRustを呼び出し、管理ホストにファイル内容を渡しません。

## Linux

Rust、Cコンパイラ、pkg-config、libfuse3-devとfuse3（3.12以降）が必要です。`/dev/fuse` が使用可能な環境で、一般ユーザーとして次を実行します。マウント先には新しい空ディレクトリを使用してください。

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

`make linux-test` はDocker内でRust、C ABI、libfuse3のプロトコル試験を実行します。マウント権限やデバイスの追加は不要です。マウントは既定で読み取り専用です。カーネルが対応していれば `readdirplus` で名前と属性を一括取得します。libfuseは処理中の要求への中断を受信できるよう複数の受信スレッドを使い、SQLiteとinode表へのアクセスは直列に処理します。 [libfuseの要求・列挙API](https://libfuse.github.io/doxygen/fuse__lowlevel_8h.html)

### 実験的な読み書きマウント

Linuxでは `rustfs --experimental-write SOURCE MOUNTPOINT` を使います。macOSの検証ホストでは「読み書きでマウント（実験機能）…」を選びます。どちらの経路でも、所有者専用の新規テストボリュームを使用してください。

読み書きマウントは、ファイル・ディレクトリの作成、部分書き込み、サイズ・所有者モードの変更、削除、renameによる原子的な置換、同期に対応します。リンクと共有ユーザー向けのアクセス権は今後の対象です。

Linuxでは、モード `000` を指定して作成したファイルも、その作成で取得した記述子から読み書きできます。新たに開くときは保存されたモードが適用されます。書き込み用に開いた記述子は、後でモードを変えたりファイルを削除・置換したりしても、元のファイルを `ftruncate` できます。

`make linux-mount-test` は、DockerのLinuxゲストで `/dev/fuse` を使い、一般ユーザーで使い捨ての参照ボリュームをマウントし、保存・置換を試します。置換前後にFUSEプロセスを強制終了し、再マウントでWALを復旧します。この試験はホストのボリュームをマウントしません。

macOSではホストに `com.apple.developer.fskit.mount`、拡張側に `com.apple.developer.fskit.fsmodule` を認可した署名環境が必要です。現在の検証環境では署名済み実マウントが未確認です。プロセス内ではSwiftからRustへの書き込み、切り詰め、置換と旧ファイルの読み取りを試験しています。 [Apple FSKitマウントAPI](https://developer.apple.com/documentation/fskit/fsclient/mountsinglevolume%28resource%3Abundleid%3Aoptions%3Acompletionhandler%3A%29)

### 時刻とディレクトリ列挙

- アクセス時刻（atime）と更新時刻（mtime）を、ナノ秒精度で個別に変更できます。Linuxの `utimensat` では現在時刻と変更省略も指定できます。ctimeは変更時に更新されます。読み取りに伴うatimeの自動更新と作成時刻の変更は対象外です。 [Linuxの時刻変更仕様](https://man7.org/linux/man-pages/man2/utimensat.2.html)
- 参照ボリュームの形式v2は、atimeと親・子IDの索引を追加します。既存のv1は読み取り専用でそのまま開けます。読み書きで開くと、整合性検査後にSQLiteトランザクションでv2へ更新し、初期atimeを既存のmtimeから設定します。v1専用の旧ビルドで同じボリュームを開く予定がある場合は、更新前のコピーを保管してください。
- Linuxのv2ボリュームは、inode ID順に列挙します。再開位置のinodeが削除されても、次のIDから継続します。`readdir` と `readdirplus` は同じ位置を使います。列挙中に変更されなかった項目は一度ずつ返ります。追加・削除・移動された項目の見え方は変更のタイミングに依存します。 [libfuseのディレクトリ列挙仕様](https://libfuse.github.io/doxygen/structfuse__lowlevel__ops.html)

### マウントの読み取り要求の期限

FSKitとlibfuse3の読み取り、ディレクトリ列挙、lookup、属性取得、拡張属性の取得・一覧には、アダプターが要求を受け付けてから既定で30秒の期限があります。Linuxでは `rustfs --request-timeout-ms 10000 SOURCE MOUNTPOINT` のように変更できます。期限超過は `ETIMEDOUT`、中断はLinuxで `EINTR`、FSKitで `ECANCELED` として返します。

中断はデータチャンク、列挙ページ、拡張属性一覧の各行、返信の境界で確認します。実行中のOS入出力は呼び出しが戻った時点で確認します。未送信のlookupや `readdirplus` の参照は返却します。Linuxではセッション終了で残りの参照とファイルハンドルを解放します。FSKitでは取り出しを開始すると新規受付を止め、キューを排出して参照を解放し、アンロードでボリュームを閉じます。FSKitの非同期メソッドはSwiftタスクの取消にも応じ、コールバック式のlookupは期限と取り出し時の取消に応じます。

### 拡張属性

拡張属性はファイルやディレクトリの識別子にひも付きます。取得・一覧・設定・削除に対応し、名称変更と再マウントを経ても値を保持します。読み取り専用マウントでは取得と一覧を利用できます。

- Linuxは `user.*` を公開します。macOSは一般の属性名に加えてFinder情報、Finderのメタデータ、テキストエンコーディング、上限内のリソースフォークを扱います。ACL、セキュリティラベル、OS固有の保護対象属性は対象外です。
- 属性名は最大255バイトです。1属性のバイナリ値と、各項目の名前一覧は最大64 KiBです。空の値も保存できます。
- `make linux-mount-test` は一般ユーザーの実マウントで、作成・置換・削除、短いバッファ、バイナリ値、通常取り出しと強制終了後の再マウントを検証します。 [libfuseの拡張属性仕様](https://libfuse.github.io/doxygen/structfuse__lowlevel__ops.html)
- macOSの署名済み実機では専用の手順を使用できます。 [FSKit拡張属性の実機試験](docs/FSKit-Xattr-Verification.md) · [Apple FSKitのXattrHandler](https://developer.apple.com/documentation/fskit/fsvolume/xattrhandler)

### Linuxの強制終了・復旧試験

`make linux-crash-test` はLinuxゲスト内の使い捨てボリュームを一般ユーザーで実マウントし、保存・置換・復旧を1,000回繰り返します。短い動作確認では `make linux-crash-test CRASH_CYCLES=5` を使えます。

1,000回の場合、ファイル同期前、一時ファイルと親の同期後、置換のコミット前、コミット成功後の応答前、置換後の親ディレクトリ同期後で各200回ずつサーバーを `SIGKILL` します。SQLiteのコミット境界で止める2種類の試験には、通常ビルドから分離した専用実行ファイルを使います。

回復後のパス・バイト列・一時ファイルの有無を照合し、置換前に開いていた記述子は旧内容を保持することを確認します。結果は最後にJSONで出力します。物理電源断は別試験です。 [受入条件と実行結果](docs/ROADMAP.md)

## カーネル直接転送の検証基盤

Rustの `fs_core::offload` は、読み取り専用のブロック媒体を扱う将来のバックエンド向けです。形式パーサーが排他下で確定した割当に対して、媒体の端点、ブロック境界、所有者、予約・共有領域、ファイル全体の論理範囲を検証します。疎ファイル、非整列の末尾、変換が必要なデータは直接転送の対象外です。個々のエクステントはSDKの長さ上限以内に分割します。 [Apple FSExtentPacker](https://developer.apple.com/documentation/fskit/fsextentpacker)

完了待ちはセッション・媒体・ファイルの世代・操作IDで区別します。分割マップは受理された最後のバイトの次から再開し、重複完了で参照を二重に解放しません。ID 0の照会に完了待ちは作りません。照会結果もカーネルに保持され得るため、媒体の割当は個々の完了や切断だけでは解放せず、OSによるI/O停止の確認まで固定します。完了済みIDはセッション中に保持し、上限に達した場合は新規の追跡操作を拒否します。 [Appleのブロックマップ仕様](https://developer.apple.com/documentation/fskit/fsvolume/kerneloffloadediohandler)

`backend-fat16` は、評価用の読み取り専用FAT16イメージから、ルート直下にある通常ファイルの割当を抽出します。破損した割当を拒否し、断片化したファイルの物理範囲からデータを復元できることを、`cargo test --locked -p backend-fat16` で確認できます。独立ツールとの照合には `mkfs.fat` と `mcopy` を用意し、`cargo test --locked -p backend-fat16 -- --ignored` を実行します。 [FAT16の検証記録](docs/ROADMAP.md#fat16イメージの割当検証)

共通の範囲検証と完了管理は `cargo test --locked -p fs-core --test offload` で確認できます。評価用FSKitアダプターは公開IOKitで媒体全体の書き込み可否と登録IDを照合します。`make test-mac` は合成媒体を使い、分割マップ・重複完了・切断後の解放を検証します。実媒体の直接転送は、OS全体での書き込み排他を確認するまで無効です。SQLite参照ボリュームは通常I/Oで動作します。 [開発状況](docs/ROADMAP.md)

`make test-mac` の後に `python3 tests/check_media_observation.py` を実行すると、マウントせずに接続した使い捨てイメージで、IOKitの書き込み可否とデバイスopenの排他を再確認できます。 [試験と結果](docs/ROADMAP.md#媒体全体の書き込み可否と完了通知)

FSKitの評価用ブロック経路では、FAT16の認識・ロード・読み取り専用検査に同じRustバリデーターを使用します。`make test-mac` では正常、別形式、破損の各イメージを判定し、検査によるイメージの変更がないことを確認します。 [認識と検査の記録](docs/ROADMAP.md#fat16ブロック媒体の認識と読み取り専用検査)

## 構成と検証

| 場所 | 内容 |
|---|---|
| [fs-core](crates/fs-core/src/lib.rs) | ボリューム単位のセッション、世代、名前、参照、範囲検査、同期 |
| [backend-reference](crates/backend-reference/src/lib.rs) | SQLite、整合性検査、索引による分割列挙、64 KiB単位のチャンクと穴の読み取り |
| [backend-fat16](crates/backend-fat16/src/lib.rs) | 評価用FAT16イメージの割当解析と直接読取用の物理範囲 |
| [fs-ffi](crates/fs-ffi/src/lib.rs) / [ヘッダー](include/fs_core.h) | ボリュームID、属性・一覧、参照とファイルハンドルの管理、読み書き、拡張属性、時刻、読取系要求の中断。ABI 1.8で作成時のハンドル取得と記述子経由のサイズ変更を追加 |
| [Extension](macos/Extension/Volume27.swift) / [Host](macos/Host/MountController.swift) | FSItem管理、読み取り、マウント要求と取り出し |
| [adapter-fuse3](crates/adapter-fuse3/main.c) | Linuxのコールバック、inodeとopen参照、エラー変換 |
| [試験](crates/backend-reference/tests/snapshot.rs) / [結合試験](tests) | 10万件の列挙、4 GiB超の疎ファイル、別プロセスとの排他、異常入力、Swift・C・libfuse3経路 |

`make test` はRustの書式・Clippy・試験、DDL一致、設計付録のPythonモデルを検査します。Pythonモデルの更新・障害注入テストはRustの書き込み機能を検証するものではありません。開発状況は [ロードマップ](docs/ROADMAP.md) に記載しています。

## ライセンス

Rust-FSKitの独自コードと文書はMITライセンスです。FUSEとの互換性は、公開仕様と既存実装の動作を参考にして新規実装で確保します。外部依存や、取り込みが必要になったファイルには配布元のライセンスを適用します。 [MITライセンス](LICENSE) · [第三者コンポーネント](THIRD_PARTY_NOTICES.md)
