# Rust-FSKit 開発状況

[設計書 §11](Rust-FSKit-Architecture.md) の段階に沿って進捗を記載します。既存のFUSE実装から移行するときは、形式仕様と操作結果を参照し、アダプターとバックエンドの新規実装を優先します。 [第三者コンポーネント](../THIRD_PARTY_NOTICES.md)

| 段階 | 状況 | 到達点・残作業 |
|---|---|---|
| P0 | 🟢 [Done] | 固定ファイルを含む参照ボリューム、macOS 27用拡張、検証ホスト、Rust静的リンク、未署名の組み込みビルド |
| P0 | ⭕️ [Pending] | 署名プロファイル、拡張の有効化、セキュリティスコープ付きディレクトリの受け渡し、Finderでの読取・ホスト終了後の継続・取り出し100回（A01） |
| P0 | 🟠 [Next] | 移植元FUSEのリポジトリ・版・ライセンス・依存関係・保存形式・権限モデルを確定し、比較用データと操作列を採取 |
| P1 | 🟢 [Done] | Rust共通コア、C ABI、SQLite読取、CLI、FSKitのプロセス内試験、Linux low-level APIの要求・応答試験 |
| P1 | 🟢 [Done] | Linuxのreaddirplusで属性を一括取得。ページの再開、パックできなかった項目・返信失敗時の参照解放、読み取り専用セッション異常時の排他解除を検証 |
| P1 | 🟢 [Done] | FSKitとlibfuse3でキャッシュ中のノード世代の衝突を拒否。Linuxのinode表を項目数に応じて拡張 |
| P1 | 🟢 [Done] | 参照ボリューム間の階層・表示名・ファイル内容とメタデータを比較する読み取り専用CLI。疎ファイルにも対応 |
| P1 | 🟢 [Done] | `import` でA02・A03の比較用ディレクトリを参照ボリュームへ一括取り込み。疎ファイル、時刻、名前を保持し、取り込みエラー時は全件取り消し |
| P1 | 🟢 [Done] | `export` と `diff --path` を実装。参照ボリュームとホスト間の往復で4 GiB超の疎ファイル、表示名、権限、時刻を照合 |
| P1 | 🟢 [Done] | `import` と `export` で拡張属性を転送。ファイルとディレクトリの空の値・バイナリ値を `diff --metadata` で照合 |
| P1 | 🟢 [Done] | `import`・`export`・`diff` に期限とシグナルによるキャンセルを接続。中断時の取り消し、一時出力の除去、ロックの解放を検証 |
| P1 | 🟢 [Done] | FSKitとlibfuse3の読み取り・ディレクトリ列挙に期限と取消処理を追加。中断時の返信と、取り出し時の処理・参照の解放を検証 |
| P1 | 🟢 [Done] | FSKitとlibfuse3のlookup・属性・拡張属性の読み取りを期限と取消処理に接続。返信できなかったlookupの参照を返却 |
| P1 | 🟠 [Next] | 選定した形式の読取バックエンド、旧版とのバイト比較 |
| P1 | ⭕️ [Pending] | A02・A03の旧実装との照合、A07・A10の実機権限と障害試験、A11の24時間負荷 |
| P2 | 🟢 [Done] | 参照ボリュームを停止中にCLIから編集可能。作成、範囲書き込み、サイズ変更、名前変更・置換、削除、同期、WAL復旧を検証 |
| P2 | 🟢 [Done] | Rustの書き込みセッションで開いたファイルを保持。削除・置換後の読書き、最後のcloseでの回収、プロセス異常終了後の回収を検証 |
| P2 | 🟢 [Done] | FSKit・libfuse3の更新コールバックをRust ABI 1.3へ接続。新規作成、書き込み、切り詰め、モード変更、削除、置換、同期を実験的マウントで提供 |
| P2 | 🟢 [Done] | Linuxで一般ユーザーによる実マウントを行い、同期済み保存、置換、旧fdの保持、置換前後でのプロセス強制終了と再マウントを確認 |
| P2 | 🟢 [Done] | Rust ABI 1.4の拡張属性をFSKit・libfuse3へ接続。Linux実マウントで、バイナリ値、作成・置換・削除、再マウント後の保持を確認 |
| P2 | 🟢 [Done] | atime・mtimeのナノ秒精度の変更と、Linuxの不変な子IDによる列挙再開を実装。Linuxの実マウントで再マウント後の時刻と、並行更新後も無関係な項目に重複・欠落がないことを検証 |
| P2 | 🟢 [Done] | LinuxでA06のプロセス強制終了試験を1,000回実行し、全回で正しい状態への復旧を確認 |
| P2 | 🟢 [Done] | FSKitで未対応のリンク作成を読み書きマウント中は `ENOTSUP`、読み取り専用時は `EROFS` で拒否 |
| P2 | 🟢 [Done] | Linux参照ボリュームでA04を検証。同名の排他的作成、親の改名、置換・削除後の記述子、権限変更後の切り詰めと再拡張を確認 |
| P2 | 🟠 [Next] | FSKit権限付きの署名環境と専用の電源断試験環境を用意し、P2の実機受入試験を進める |
| P2 | ⭕️ [Pending] | 署名済みFSKitでの実マウント、Finder保存と[拡張属性](FSKit-Xattr-Verification.md)、隔離媒体での物理電源断、未実施のA04–A07。既定のマウントは読み取り専用 |
| P3 | 🟢 [Done] | 直接読取用の物理・論理範囲と割当の検証、分割マップ、完了待ち、重複完了と媒体切断時の参照管理をRustに実装。合成データで12試験に合格 |
| P3 | 🟢 [Done] | 評価用FAT16イメージの割当を読み取り、所有者と範囲を検証してRustの直接読取セッションへ接続 |
| P3 | 🟢 [Done] | 評価用FSKitアダプターの読み取り専用packerと完了コールバックをRustへ接続。拡張プロセス内の媒体の排他保持とアンロード時の解放を実装・模擬検証 |
| P3 | 🟢 [Done] | 公開IOKitから媒体全体の書き込み可否と照合用の登録IDを取得。判定不能や差し替えを拒否し、同一媒体の別パーティションも拡張内で排他保持。完了通知の型警告を解消 |
| P3 | 🟢 [Done] | FSKitのブロック媒体認識・ロード・読み取り専用検査を、評価用FAT16の共通Rustバリデーターへ接続。使い捨てイメージで誤認識と破損の拒否を確認 |
| P3 | 🟠 [Next] | 移植元の形式を確定し、その形式の割当・名前空間の読み取りを接続 |
| P3 | ⭕️ [Pending] | 署名済みFSKitによるブロック媒体の認識・検査・実マウント、OS全体での書き込み排他、直接転送・切断を含むA08、通常I/Oとの性能比較。実媒体の直接転送は無効 |
| P3 | 🔴 [Later] | 遠隔バックエンド向けの版付きキャッシュとA09 |
| P4 | 🟢 [Done] | macOSホストに起動セッション内でのマウント状態復元と、署名権限・拡張登録・有効化の案内を追加。復元判定を開発試験で確認 |
| P4 | 🔴 [Later] | Tauri 2管理アプリ、macOS 26互換、署名・公証・配布、更新・復旧 |

### レビュー反映

FSKitとlibfuse3は、OSからの後続要求で使われるIDに、別世代のエントリーを上書きしない。衝突時は新しく取得したRust側の参照を返し、既存の参照を保持する。Linuxのinode表は64バケットから始まり、項目数に応じて拡張する。 [FSKitのキャッシュ](../macos/Extension/Core.swift) · [Linuxのキャッシュ](../crates/adapter-fuse3/main.c) · [libfuseのinodeと世代](https://libfuse.github.io/doxygen/structfuse__entry__param.html)

ホストはFSKitが返したマウント先を保存し、起動セッションID、VFSのファイルシステムID、形式、マウント元が現在のマウントと一致した場合にメニューを復元する。起動セッションIDを取得できない環境では、実行中のホストでのみマウントを追跡する。Finder表示と取り出しの直前にも照合する。署名不足、拡張の未登録、拡張の無効化の案内は英語・日本語・簡体字中国語に対応する。署名済みホストでの再起動から取り出しまでの確認はA01に含める。 [ホストの復元処理](../macos/Host/MountRecord.swift) · [AppleのマウントAPI](https://developer.apple.com/documentation/fskit/fsclient/mountsinglevolume%28resource%3Abundleid%3Aoptions%3Acompletionhandler%3A%29)

2026年12月24日、`make test-mac` と未署名の `make mac-build` が成功した。復元試験では同じマウントの記録を受理し、取り外し済み、同じパスにある別媒体、別の起動セッションの記録を拒否した。Linuxでは10万件のinode保持と解放、世代衝突時のLOOKUP・READDIRPLUSの拒否、`make linux-mount-test` の実マウント回帰を確認した。短縮版のSIGKILL回帰試験も20回すべて通過した。 [復元試験](../tests/MountRecordTest.swift) · [Linuxのプロトコル試験](../tests/fuse.c)

並列読取を検討する際は、通常I/Oの連続・ランダム読みと大量項目の列挙を計測し、inode表の探索、キュー待ち、SQLiteの読取を区別する。移植元が確定した段階で、フォーマット間で共通に必要な読取処理を決め、`import` と `diff` で採取したA02・A03のデータを照合する。

### 参照ボリューム間の差分検証

`backend-reference diff` は、ディレクトリを分割列挙し、正規化した名前で項目を対応づけて表示名の違いも検出する。ファイル内容は割当済みチャンクを順に比較し、未割当領域と明示的なゼロを同じバイト列として扱う。同じ長さで異なる場合は最初の不一致位置を出力する。オプションで権限、atime・mtime、拡張属性の有無と値を照合できる。 [比較実装](../crates/backend-reference/src/compare.rs)

2026年12月26日、macOSとLinuxのCLI試験3件に合格した。260項目を逆順で作ったボリュームの対応づけ、日本語の合成・分解表現、4 GiBを超える疎ファイルでの不一致位置、バイナリ拡張属性、ロック中の拒否を検証し、比較前後のSQLiteファイルが一致することを確認した。`make test-mac`、未署名の `make mac-build`、`make linux-mount-test` も成功した。 [CLI試験](../crates/backend-reference/tests/diff.rs)

### A02・A03の比較用データ取り込み

`backend-reference import` は、通常ファイルとディレクトリを新規の宛先に1トランザクションで作成する。元の名前、権限ビット、atime・mtimeを保持し、ゼロだけのチャンクは格納しない。ホストが `SEEK_DATA` に対応する場合は穴を読み飛ばし、未対応の場合は順に読み取る。記述子を基準にたどり、リンク、特殊ファイル、名前の衝突、参照ボリュームの格納ディレクトリ、処理中に検出した入力の変化を拒否する。元データは更新を停止した状態で取り込む。 [取り込み実装](../crates/backend-reference/src/editor/import.rs) · [Linuxのlseek仕様](https://man7.org/linux/man-pages/man2/lseek.2.html)

2026年12月26日、取り込み専用試験はmacOSで2件、Linuxで3件が合格した。4 GiB超の疎ファイルの論理サイズとチャンク境界のデータを保持し、SQLiteファイルは512 KiB未満だった。既存の宛先やリンクは拒否され、Linuxでは合成・分解表現の名前衝突で先に取り込んだ項目も取り消された。`make test-mac`、未署名の `make mac-build`、`make linux-mount-test` が成功した。Linuxの実マウントでは、分解形の表示名、合成形での検索、4 GiB超の位置からEOFまでの読取とナノ秒精度の時刻を確認した。 [CLI試験](../crates/backend-reference/tests/import.rs) · [Linux実マウント試験](../tests/mount_linux.py)

macOSのデバッグビルドで空ファイル10万件を2つのボリュームに取り込み、各ボリュームに10万件を1回のコミットで追加できた。`diff` の照合結果は差分0件だった。今回の1回の計測では取り込みは各48.14秒と50.03秒、照合は44.03秒だった。Linuxの既存の強制終了回帰試験も20/20回合格した。移植元とのA02・A03の照合は、移植元の確定後に行う。 [強制終了試験](../tests/mount_linux_crash.py)

### A02・A03の書き出しと往復検証

`backend-reference export` は参照ボリュームから割当済みのチャンクを読み、ホスト上の新規ディレクトリに書き出す。出力は一時ディレクトリに作成し、完成後に既存の名前を置き換えずに公開する。書き出し先で保持した権限とatime・mtimeは設定直後に確認する。macOSではディレクトリの列挙を開始するだけでatimeが変わる場合があるため、`import` で取り込み元のルートの時刻を列挙用記述子を開く前に取得するよう修正した。 `diff --metadata --path PATH` は対象のディレクトリ自体を含むサブツリーを照合する。 [書き出し実装](../crates/backend-reference/src/export.rs) · [往復試験](../crates/backend-reference/tests/export.rs)

2026年12月26日、macOS 27.3（arm64）とLinux Docker（aarch64）で書き出し試験が各2件合格した。`import` → `export` → `import` を実行し、合成形と分解形の日本語名、絵文字、ファイルとディレクトリの権限、ナノ秒精度のatime・mtime、4 GiB超の疎ファイルを `diff --metadata --path capture` で照合した。両環境とも終了コード0で差分は0件。混在データを持つ疎ファイルの割当は4 MiB未満で、`SEEK_DATA` は1 GiBの位置から4 GiB以降まで読み飛ばした。全域が穴のファイルは割当0ブロックだった。4 GiB超の位置にある1バイトを変更すると、差分がその位置を報告した。既存の宛先とシンボリックリンクの保持、途中で失敗した際の一時出力の除去、書き出し前後のSQLiteファイルの一致も確認した。 [試験コード](../crates/backend-reference/tests/export.rs)

macOSの `make test-mac` と、Linuxの `make linux-mount-test` によるlibfuse3実マウントの回帰試験も成功した。 [Linux実マウント試験](../tests/mount_linux.py)

### 拡張属性の取り込み・書き出し

`import` は開いているファイルとディレクトリの記述子から属性を読み、既存のSQLiteトランザクション内で保存する。Linuxでは `user.*` を、macOSでは既存の参照形式で対応する名前を転送する。`export` は公開前に属性を設定して値を再読取し、出力先で対応できない属性がある場合は公開を中止する。空の値は属性が存在する状態として保持する。 [転送実装](../crates/backend-reference/src/xattr/host.rs) · [Linuxの属性名前空間](https://man7.org/linux/man-pages/man7/xattr.7.html)

2026年12月26日、macOS 27.3（arm64）とLinux Docker（aarch64）で試験が各3件合格した。ファイル、読み取り専用ファイル、ディレクトリの空の値と、NULや `0xff` を含むバイナリ値を `import` → `export` → `import` で転送した。ホスト上の書き出し結果も直接読み、両環境で `diff --metadata --path capture` が終了コード0、差分0件となった。空の属性を削除すると `xattr-only-left`、バイナリ値を変更すると `xattr-value` が報告された。macOSでは通常のDarwin属性名も往復し、64 KiBを超える値で取り込み全体が取り消された。LinuxではDarwin固有名の書き出しを拒否し、出力先が作られないことを確認した。 [往復・拒否試験](../crates/backend-reference/tests/export.rs)

`make test-mac` と `make linux-mount-test` が成功した。Linuxの実マウントでは、取り込んだディレクトリの空の属性値とファイルのバイナリ属性値を一般ユーザーから読み取れた。 [Linux実マウント試験](../tests/mount_linux.py)

### CLI一括処理の期限とキャンセル

`import`・`export`・`diff` は、単調時計に基づく `--timeout-ms` と `SIGINT`・`SIGTERM` に対応する。ボリュームの整合性検証中はSQLiteのプログレスハンドラで期限とキャンセルを確認する。一括処理では項目、データチャンク、拡張属性ごとに確認し、取り込みのコミットと書き出しの公開直前にも確認する。SQLiteのロールバックやチェックポイント、書き出し用の一時ディレクトリの削除は完了させてからロックを解放する。`diff` は出力先のパイプが詰まっても期限を確認する。 [CLI実装](../crates/backend-reference/src/main.rs) · [SQLiteのプログレスハンドラ](https://www.sqlite.org/c3ref/progress_handler.html)

2026年12月26日、macOS 27.3（arm64）とLinux Docker（aarch64）の6,000ファイル試験で、3コマンドを処理途中のシグナルで中断した。`import` と `export` は処理途中で期限を超過する場合も検証した。`import` は未コミットのWALページが書かれた後に中断し、元のSQLiteファイルとバイト単位で一致した。WAL・SHMを残さず、再オープンできた。`export` は一時ディレクトリにファイルが作られた後に中断し、宛先と一時出力のどちらも残らなかった。`diff` は差分の出力開始後に中断し、別の試験では出力パイプを満杯にした状態で期限超過を確認した。いずれも両ボリュームを直後に再オープンできた。終了コードはシグナルで `130`、期限超過で `124` だった。 [キャンセル試験](../crates/backend-reference/tests/cancel.rs)

最終版のキャンセル試験は両環境で各2件が合格した。macOSの `make test-mac` とLinuxの `make linux-mount-test` による結合・実マウント回帰試験も成功した。

### マウント経由の読み取り・列挙の期限とキャンセル

ABI 1.6の読み取り・列挙は、アダプターが所有する取消状態と期限を同期コールバックで確認する。期限は既定30秒で、データチャンクや列挙ページの境界でも確認する。libfuse3は中断通知を読み取れるよう複数の受信スレッドを使い、SQLiteとinode表の操作を直列化する。送れなかった `readdirplus` の参照は、未パック分とパック済みの両方を返却する。FSKitはSwiftタスクの取消を要求へ伝え、取り出し時に読取受付を止めてキューを排出してから参照を解放する。 [C ABI](../include/fs_core.h) · [FUSE中断仕様](https://docs.kernel.org/filesystems/fuse/fuse.html) · [FSKit実装](../macos/Extension/Core.swift)

2026年12月26日、macOS 27.3（arm64）の `make test-mac` に合格した。C ABI試験では、期限切れの読取は返却件数0となり、取り消された列挙は参照を取得しなかった。Swiftのプロセス内試験では読取タスクの取消、列挙の期限超過、列挙中に取り出し処理を開始した場合のキュー排出と項目参照の解放を確認した。アンロード相当のクローズ後にボリュームを開き直せた。署名済みmacOS実機試験は引き続き保留。 [C ABI試験](../tests/abi.c) · [Swift結合試験](../tests/Bridge.swift)

同日、Linux Docker（aarch64）では一般ユーザーで実マウントし、同期読み取りと `readdirplus` に対するカーネルの中断通知、`readdir` の期限切れ、読み書きマウントの読取中にサーバーを終了した場合を検証した。列挙の中断は項目参照の取得後に発生させ、返信に使われなかった参照を破棄した。通常の取消・期限超過後は要求を再試行でき、全4ケースでアンマウント後に残留WAL・SHMがなく、ボリュームを再オープンできた。同期読取の試験では、先読み由来の非同期要求と区別するために専用バイナリで直接読み取りを指定した。 [実マウント試験](../tests/mount_control.py) · [Linuxの中断通知](https://docs.kernel.org/filesystems/fuse/fuse.html)

最終版のアダプターでLinux実マウントの既存回帰試験も通過した。書き込み・置換時に `SIGKILL` する短縮回帰試験はLinux 7.0.14-linuxkitで20/20回が合格し、実マウント41回を確認した。 [実マウント回帰](../tests/mount_linux.py) · [強制終了試験](../tests/mount_linux_crash.py)

### lookup・属性取得・拡張属性の期限とキャンセル

ABI 1.7でlookup、属性取得、拡張属性の取得・一覧を既存の読取要求の取消状態に接続した。Rustはlookupの参照取得直前と、属性を返す直前に取消を確認する。拡張属性一覧は行ごとにも確認する。アダプターが参照を取得した後、返信前に中断したときは、その要求が取得した1件を返却する。FSKitのlookupは `tryReclaim` と同じキューで返信し、コールバック式の入口では期限と取り出し時の取消を扱う。非同期の属性取得と拡張属性取得はSwiftタスクの取消にも応じる。 [C ABI](../include/fs_core.h) · [FSKitのlookup](https://developer.apple.com/documentation/fskit/fsvolume/handler/lookupitem%28named%3Ain%3Acontext%3Areplyhandler%3A%29) · [libfuseの中断API](https://libfuse.github.io/doxygen/fuse__lowlevel_8h.html)

2026年12月26日、Linux Docker（aarch64）の実マウントで、lookupのクライアント中断とサーバー終了、属性取得の期限切れ、拡張属性取得の中断と一覧の期限切れを検証した。lookupは参照取得後に停止させ、どちらの中断経路でもキャッシュ参照数が0に戻った。新規5ケースすべてで取り出し後にWAL・SHMが残らず、再オープンできた。従来の実マウント回帰と、C ABI・libfuse3プロトコル試験も通過した。 [実マウント試験](../tests/mount_control.py) · [C ABI試験](../tests/abi.c)

同日、macOS 27.3（arm64）の `make test-mac` に合格した。C ABIで中断されたlookupが参照を取得せず、属性・拡張属性の中断・期限超過時に出力を返さないことを確認した。Swift結合試験では属性取得の期限切れ、取得中の拡張属性タスクの取消、参照取得後に取り出されたlookupを検証した。他のlookupが保持していた参照は返信失敗時点で維持され、取り出しで解放された。アンロード相当のクローズ後にボリュームを開き直せた。署名済みmacOS実機試験は引き続き保留。 [Swift結合試験](../tests/Bridge.swift)

## 検証記録

- macOS 27.3 / arm64、Xcode 27.3でRust 10試験、C ABI、Swiftからのリソース識別・同一項目の再検索・読取・書込拒否・再接続を検証。未署名のアプリ内に拡張を確認。
- 初期のLinux Docker検証でRust 10試験、C ABI、libfuse3の初期化、検索、open、部分読取、列挙、解放、書込用openの拒否を検証。後続の実マウント試験は下記参照。
- 設計付録のPythonモデル9試験を再実行。モデルと製品コードの合否は独立して扱う。
- 旧ドライバの比較基準は未取得。速度改善、電源断、直接転送は未評価。
- P2の編集試験で、チャンク境界の部分書き込み、縮小後の再拡張、置換・循環の検査、入力失敗時のロールバック、操作途中と確定後の子プロセス終了を確認。

- ABI 1.2で、列挙時に取得した参照を応答の成否に応じて解放。プロセス内でlibfuse3の応答失敗を再現し、余分なlookup参照が残らないことを確認。
- 名前の置換後に新旧ハンドルが別の内容を返すこと、旧ハンドルからの書き込みが新ファイルへ届かないこと、異常終了後に切り離されたファイルだけを回収することを確認。

- Linuxのカーネルを通した試験では、置換前に強制終了すると元のファイルと保存済み一時ファイルが残り、置換後に強制終了すると置換先に新しい内容が残ることを確認。Swiftの書き込み結合試験とXcodeビルドも実施。
- Linuxでは410項目を複数の `getdents64` 呼び出しで列挙し、途中で再開位置の項目の削除、改名、追加を実行して、変更されなかった項目が一度ずつ返ることを確認。atime・mtimeのナノ秒、現在時刻指定、変更省略、プロセス強制終了後の再マウントによる保持も確認。macOSではSwift結合試験とXcodeビルドに成功。

## A04 Linux実マウント試験

ABI 1.8の作成操作は、新規ファイルの属性、lookup参照、開いた記述子を一緒に返す。Linuxは指定モードでファイルを保存し、作成時に取得した記述子には要求されたアクセス権を与える。`ftruncate` は書き込み用に開いた記述子と対象ノードの一致を確認してからサイズを更新する。パスによる切り詰めは現在のモードで判定する。 [C ABI](../include/fs_core.h) · [libfuseの作成・属性更新API](https://libfuse.github.io/doxygen/structfuse__lowlevel__ops.html)

2026年12月26日、`make linux-mount-test` で一般ユーザーによる実マウントに合格した。モード `000` の作成直後の記述子で書き込めること、同名への同時作成は一方だけが成功すること、親の改名と同名ファイルの再作成を経ても古い記述子が元のファイルを指すことを確認した。モード変更後に切り詰めて再拡張した領域はゼロで埋まり、再マウント後も保持された。C ABI試験では読み取り専用・解放済み・別ノードのハンドルでの切り詰め拒否と、最後の参照を返した後の回収を確認した。署名済みFSKitでのA04は保留。 [実マウント試験](../tests/mount_linux.py) · [C ABI試験](../tests/abi.c)

macOSでは `make test-mac` と未署名の `make mac-build` に合格した。Linuxで強制終了からの復旧を20回再試験し、全回で復旧した。CLIのキャンセル試験は、小さなファイルとWALに未確定ページを早く書き出すための大きなファイルを組み合わせ、端末負荷の影響を減らした。シグナルと期限切れの回帰試験はmacOSとLinuxの両方で通過した。 [キャンセル試験](../crates/backend-reference/tests/cancel.rs)

## A06 Linux実マウント試験

2026年12月21日に `make linux-crash-test` を実行。Docker DesktopのLinuxゲスト（`7.0.14-linuxkit`、aarch64）で一般ユーザー（UID 65534）として実マウントし、**1,000回合格、失敗0回**。FUSEサーバーへの `SIGKILL` 1,000回、実マウント2,001回、試験本体の経過時間は70.19秒。

| 強制終了の位置 | 合格数 | 再マウントで確認した状態 |
|---|---:|---|
| 一時ファイルへのwrite後、明示的なファイル同期前 | 200/200 | 置換先は旧版。同期前の一時ファイルは未作成または新データの先頭部分を許容 |
| 一時ファイルと親ディレクトリの同期後、rename前 | 200/200 | 置換先は旧版。一時ファイルの全内容を保持 |
| renameが名前空間を変更した後、SQLiteのコミット前 | 200/200 | 未確定のrenameを取り消し、置換先は旧版。一時ファイルの全内容を保持 |
| SQLiteのコミット成功後、renameの応答前 | 200/200 | 置換先は新版。一時ファイルの名前は消滅 |
| renameの応答後、親ディレクトリの同期後 | 200/200 | 置換先は新版。一時ファイルの名前は消滅 |

毎回、マウント経由でバイト列とディレクトリの内容を照合。処理を完了してから取り出し、WALが残らないことも確認した。応答が得られる置換では、並行読取が完全な旧版か新版だけを返し、置換前に開いた記述子が旧版を保持することを検証。最後の版は正常取り出し後、読み取り専用CLIでも再照合した。 [試験コード](../tests/mount_linux_crash.py)

### macOSと物理電源断

- macOS 27.3 / Xcode 27.3で、Swift・C ABI・Rustの結合試験と未署名の組み込みビルドが成功。ローカルXcodeのプロファイル7件を確認し、ホストの `com.apple.developer.fskit.mount` と拡張の `com.apple.developer.fskit.fsmodule` を認可するプロファイルは各0件だった。署名済みFSKitの実マウントは保留。 [macOS実機手順](FSKit-Xattr-Verification.md)
- 外付け物理ディスクは0台で、電源を独立して遮断できる専用試験媒体は確認できなかった。物理電源断は未実施。今回の結果はLinux上のプロセス強制終了からの復旧を示す。物理電源断の合否は、破棄できる媒体上で同期成功済みの版を別系統に記録し、電源再投入後に照合して判断する。 [SQLiteのWAL同期](https://www.sqlite.org/wal.html)

## P3 直接転送の開発環境検証

`cargo test --locked -p fs-core --test offload` で、合成した割当と完了通知を使う12試験が合格した。macOSでは `make test-mac`、Linux Dockerでは `make linux-mount-test` で同じ12試験を再実行し、両方で合格した。Swift・C ABIの結合試験と、Linuxの通常I/Oでの実マウント回帰試験も通過した。

| 検証項目 | 確認結果 |
|---|---|
| 範囲と所有者 | 512 Bの論理ブロックと4 KiBの物理境界、媒体の端点、ゼロ長、符号付き64ビットの桁あふれ、物理・論理の重複を検査。合成ディスクから組み立てた読取結果に、予約・共有・別ファイル領域の値が混入しなかった |
| 転送経路 | 疎領域、非整列の末尾、変換が必要なデータは通常経路。無効な範囲を受けても確定済みの経路は変わらない |
| 分割マップ | SDKの長さ上限を越える領域を分割。同じ操作IDの続きは受理済みの範囲を再送せず、満杯のpackerに対して完了待ちを誤って増やさない |
| 完了と切断 | ID 0の照会で完了待ちを作らず、成功・失敗・部分範囲、完了の重複、別媒体・別セッション・旧世代を区別。切断後は新規マップを拒み、OS停止確認まで残る参照を保持する |

この結果はソフトウェアで再現したA08の検証範囲を示す。SQLite参照ボリュームは通常I/Oを継続する。実媒体を使うA08、P2の署名済みmacOS実機試験と物理電源断試験は保留。 [P3試験コード](../crates/fs-core/tests/offload.rs) · [Appleのブロックマップと完了通知](https://developer.apple.com/documentation/fskit/fsvolume/kerneloffloadediohandler)

### FAT16イメージの割当検証

移植元の保存形式は未指定のため、公開仕様のあるFAT16を評価用に選んだ。入力は先頭がFAT起動セクタで、ルート直下に通常ファイルを置いた読み取り専用イメージ。パーティション表の解釈とサブディレクトリは評価対象外。 [Microsoft FAT仕様](https://www.pcjs.org/documents/papers/microsoft/MS_FAT_OVERVIEW_103-2000-12-06.pdf)

起動セクタの幾何情報、FATの複製、ルート項目、クラスタの所有関係を読んで `MediumLayout` を生成する。異なるファイルによるクラスタの共有、循環、未参照の割当やFATの不一致があればイメージを拒否する。空ファイル、クラスタを使い切らないEOF、媒体の物理ブロック境界と合わないファイルには直接読取用の割当を生成しない。実行時の排他保持と割当の固定は媒体アダプターが担う。 [実装](../crates/backend-fat16/src/lib.rs)

2026年12月21日、macOS 27.3（arm64）とLinux Docker（aarch64）で割当試験が各9件合格。断片化したファイルを1エクステントずつ取得し、再構成したバイト列、EOFを越える要求の拒否、重複完了を照合した。切断とOS停止通知を模擬し、媒体を解放できる時点も検証した。macOSでは `make test-mac` でC ABI・Swift結合試験、Linuxでは `make linux-mount-test` でSQLite参照ボリュームのFUSE実マウント回帰試験が合格した。 [試験コード](../crates/backend-fat16/tests/allocation.rs)

macOS標準の `newfs_msdos` が作成した32 MiBのFAT16イメージでも、幾何情報、FATの複製、空のルートディレクトリを読み取れた。Linuxでは `mkfs.fat`（dosfstools 4.2）が作成した別の32 MiBイメージに `mcopy` で2ファイルを書き込み、6,144 Bのファイルで物理範囲から復元したバイト列と `mcopy` の読み取り結果が一致した。4,095 Bのファイルには通常I/Oが選ばれた。外部ツール照合の1試験は `cargo test --locked -p backend-fat16 -- --ignored` で再実行できる。 [外部ツール照合試験](../crates/backend-fat16/tests/allocation.rs)

### FSKitの割当・完了コールバック

評価用アダプターは、`FSBlockDeviceResource` の容量とブロックサイズを使い、Rustで検証したFAT16の割当だけを `FSExtentPacker` の読み取り専用エクステントへ渡す。packerが追加不可を返した場合も直前のエクステントを受理済みとして扱う。割当と完了は同じワーカー上で処理し、完了待ちを一度だけ解消する。ファイルの末尾が整列しない場合はRustの通常読取を使用する。 [Swiftアダプター](../macos/Extension/BlockVolume27.swift) · [Rustとの接続](../crates/fs-ffi/src/offload.rs) · [AppleのFSExtentPacker](https://developer.apple.com/documentation/fskit/fsextentpacker)

リソースは同一BSD名または同じ全体媒体のIOKit登録IDにつき、拡張プロセス内で1セッションだけが保持する。取り消しやアンマウント後に新規マップを止め、アンロード時に媒体参照と未完了の操作を解放する。マウント済みのボリュームではアンマウント通知を確認するまで参照を保持する。実媒体の直接転送は無効。 [媒体保持の実装](../macos/Extension/BlockTransfer.swift)

2026年12月21日、macOS 27.3 / Xcode 27.3の `make test-mac` で、合成FAT16媒体とpackerの代替コールバックを使うSwift・C ABI・Rust結合試験に合格。2,048 Bを1,024 Bずつ受け取り、順序と内容を照合した。完了ハンドラーへの重複通知、転送途中の切断、解放前の再取得拒否、アンロード時の未完了1件と媒体参照の解放、同名媒体の再取得までを再現した。 [結合試験](../tests/BlockTransferTest.swift)

`make mac-build` で署名を無効にしたアプリとFSKit拡張のビルドが成功した。`make linux-mount-test` でSQLite参照ボリュームのFUSE実マウント回帰試験にも合格した。

### 媒体全体の書き込み可否と完了通知

| 公開インターフェース | 確認結果 |
|---|---|
| FSKit | `FSBlockDeviceResource.isWritable` は対象リソースの書き込み可否を示す。公開APIにはデバイスFDや、取得済みFDをFSKitへ引き渡して使う操作がない。 [FSBlockDeviceResource](https://developer.apple.com/documentation/fskit/fsblockdeviceresource) |
| Disk Arbitration | `DADiskClaim` はディスクの調停を行う。公開実装ではデーモンがclaimと解放コールバックを管理しており、デバイスopenを排除する書き込みロックとしての契約は確認できなかった。 [DADiskClaim](https://developer.apple.com/documentation/diskarbitration/dadiskclaim(_:_:_:_:_:_:)) · [Apple公開実装](https://github.com/apple-oss-distributions/DiskArbitration/blob/main/diskarbitrationd/DARequest.c#L151-L249) |
| BSDロックとIOStorage | 一般の `flock` は協調ロック。Apple公開の `IOMediaBSDClient` ではデバイスopen時の `O_EXLOCK` をIOStorageの排他アクセスに変換する。FSKitが保持するFDにこのフラグを指定する公開手段は確認できなかった。 [flock(2)](https://developer.apple.com/library/archive/documentation/System/Conceptual/ManPages_iPhoneOS/man2/flock.2.html) · [Apple公開実装](https://github.com/apple-oss-distributions/IOStorageFamily/blob/main/IOMediaBSDClient.cpp#L874-L990) |
| IOKit | 公開レジストリーの `IOMedia` の `Whole`、`Writable` と登録IDを照合できる。観測値からキャッシュ済みマップの寿命全体にわたる書き込み排他や、仮想媒体の背後にあるファイルの不変性は確定できない。 [IOKitの媒体プロパティ](https://developer.apple.com/library/archive/documentation/DeviceDrivers/Conceptual/IOKitFundamentals/Families_Ref/Families_Ref.html) |

評価用ブロック経路は、BSD名に対応するIOMediaからサービスの親をたどり、中間層も含めて読み取り専用と報告される場合に限り開く。親が複数ある場合、必要な属性がない場合、最後のIOMediaが全体媒体でない場合は拒否する。割当の解析前後と読取・マップ時に再照合し、書き込み可能への変化や登録IDの変更を検出すると新規I/Oを止める。署名済み拡張からの実リソース取得、OS全体の書き込み排他、実媒体での直接転送と物理電源断は引き続き保留。 [観測と照合の実装](../macos/Extension/WholeMediaObservation.swift) · [媒体保持と再検査](../macos/Extension/BlockTransfer.swift)

完了のObjective-CセレクターはSDKと同じ型で宣言し、成功時の `nil` をSwiftへ渡す前にステータス0へ変換する。エラー値も同じ境界で正規化する。開発試験はObjective-Cセレクターに成功・失敗・重複の通知を送り、未完了操作を一度だけ解放することを確認した。SwiftとObjective-Cの警告をエラー扱いにした `make test-mac` と未署名の `make mac-build` が成功。 [完了通知の実装](../macos/Extension/BlockCompletion.m) · [Appleの完了通知仕様](https://developer.apple.com/documentation/fskit/fsvolume/kerneloffloadediohandler/completeio(for:offset:length:status:flags:operationid:replyhandler:))

2026年12月21日、macOS 27.3で `python3 tests/check_media_observation.py` を実行。ファイルシステムをマウントせずに64 MiBの使い捨てGPTイメージを接続し、読み取り専用時は全体とパーティションが同じ全体媒体IDに解決された。書き込み可能時は双方が拒否され、取り外し後は媒体を見つけられないことを確認した。合成したレジストリーを使う結合試験でも、読み取り専用スライスの背後にある書き込み可能な媒体、媒体差し替え、別パーティションからの二重取得を拒否した。 [実イメージ試験](../tests/check_media_observation.py) · [合成媒体試験](../tests/BlockTransferTest.swift)

パーティションなしのイメージでは、全体のrawデバイスを `O_RDONLY | O_EXLOCK` で開いている間、別プロセスからのブロック・raw両ノードの読み取り用と書き込み用openはすべて `EBUSY` となり、閉じると再び成功した。通常の読み取りopenが先にある場合も排他openは `EBUSY` だった。GPTイメージでは取得自体が `EBUSY` となる試行があり、取得できた回ではパーティション側の読み取り・書き込み用openも拒否された。検証はFDの取得と解放だけで行った。この排他は読み取り用のopenにも影響し、FSKitに排他FDを引き渡す公開APIは確認できていない。 [デバイスopenの試験](../tests/check_media_observation.py)

### FAT16ブロック媒体の認識と読み取り専用検査

FSKitの `probeResource`、`loadResource`、`startCheck` が共通のRustバリデーターを使うようにした。起動セクタのジャンプと署名、BPBの幾何情報、クラスタ数によるFAT種別、FATの複製とクラスタ所有者、公開する短い名前を検査する。未対応の形式や構成は認識対象外とし、認識できる候補の割当破損やカタログの衝突はエラーで拒否する。ブロックリソースを受け付けるモジュール設定を有効にし、自動マウント用の媒体一致規則は追加していない。 [FSKitの認識処理](../macos/Extension/FileSystem.swift) · [Rustの検査処理](../crates/fs-ffi/src/offload.rs) · [Appleの媒体認識API](https://developer.apple.com/documentation/FSKit/FSUnaryFileSystemOperations/probeResource%28resource%3AreplyHandler%3A%29)

検査タスクは現在ロード中のブロック媒体だけを再解析し、ロード時と異なるカタログ・割当、破損、修復やフォーマットの要求を拒否する。修復書き込みは実装していない。専用チェックのオプションは `-n` と `-q` に限定し、どちらも全メタデータを読み取り専用で検査する。直接転送は無効。 [読み取り専用検査](../macos/Extension/FileSystem.swift) · [Appleの媒体検査API](https://developer.apple.com/documentation/fskit/fsmanageableresourcemaintenanceoperations)

2026年12月21日、macOS 27.3 / Xcode 27.3の `make test-mac` で標準の `newfs_msdos` を使った使い捨てイメージ10件を検証した。正常なFAT16は認識・ロード・検査に成功し、FAT12・FAT32・FAT16表記を付けたFAT12とMBRの模擬入力は認識対象外になった。対応範囲外のサブディレクトリ、FAT複製の不一致、クラスタ共有、大小文字を無視した名前の衝突、媒体容量を越えるBPBは拒否された。ロード後の破損と有効な名前変更も再検査で検出し、全イメージで検査の前後の内容が一致した。 [イメージ試験](../tests/check_fat16_recognition.py) · [Swift結合試験](../tests/BlockRecognitionTest.swift)

未署名の拡張を含む `make mac-build` も成功した。この試験は正規のFSKitリソースと同じSwift・Rust処理を通常ファイルの読み取り専用アダプターから呼び出す。署名済みmacOS実機でのFSKitデーモンからの呼び出し、直接転送、物理電源断は保留。
