# 第三者コンポーネント

Rust-FSKitの独自コードと文書にはMITライセンスを適用します。外部ライブラリとヘッダーには各配布元のライセンスが適用されます。 [MITライセンス](LICENSE)

| コンポーネント | 使用箇所とライセンス |
|---|---|
| libfuse3 | Linuxアダプターはシステムの `fuse_lowlevel.h` を参照し、共有ライブラリ `libfuse3.so` に動的リンクします。libfuseの `lib/` と `include/` はLGPL 2.1です。ヘルパー、サンプルなどにはファイルごとの条件を確認してください。 [libfuse LICENSE](https://github.com/libfuse/libfuse/blob/master/LICENSE) |
| Linux FUSE UAPI | Linuxの結合試験はシステムの `linux/fuse.h` を参照します。上流ではLinuxシステムコール例外付きGPL 2.0またはBSD-2-Clauseが指定されています。 [Linux FUSE UAPIヘッダー](https://github.com/torvalds/linux/blob/master/include/uapi/linux/fuse.h) |
| SQLite | `libsqlite3-sys` の `bundled` 機能でSQLite本体をビルドします。SQLite本体はパブリックドメインです。Rustのバインディングにはクレート側のライセンスが適用されます。 [SQLite Copyright](https://www.sqlite.org/copyright.html) |
| signal-hook | 参照ボリュームCLIで `SIGINT` と `SIGTERM` を受け付けるために使用します。MITまたはApache-2.0のデュアルライセンスです。 [signal-hook](https://docs.rs/crate/signal-hook/0.4.6) |
| Rust依存クレート | 使用バージョンは `Cargo.lock` を参照してください。コンパイル済みの成果物を配布する際は、対象プラットフォームで組み込まれる依存クレートの著作権表示と、選択したライセンスが求める文書を同梱してください。 |

## FUSE互換機能の実装方針

公開API、プロトコル仕様、既存実装の入出力を参照し、Rust-FSKitのアダプターとバックエンドは原則として新規に実装します。互換性は同じ入力に対する操作結果、属性、エラーの比較で確認します。

現在のLinuxアダプターと試験コードはRust-FSKitの実装です。このリポジトリにはlibfuseのソース、サンプル、LinuxのFUSEヘッダーをコピーしていません。

既存のFUSEファイルシステムからコードを移植する場合は、ファイルごとに出典、上流の版またはコミット、ライセンスを記録します。著作権表示、SPDX識別子、ライセンス文書を保持し、変更や再配布にはそのライセンスの条件を適用します。ライブラリ本体や補助プログラムを成果物に同梱する場合も、同梱対象ごとのライセンス文書・ソース提供条件を満たします。 [libfuseのライセンス区分](https://github.com/libfuse/libfuse/blob/master/LICENSE)
