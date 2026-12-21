# macOS実機でFSKitの拡張属性を検証する

## 署名とマウント

1. macOS 27以降のApple Silicon Macで `make mac-project` を実行します。Xcodeで `macos/RustFSKit.xcodeproj` を開き、両ターゲットに同じ開発チームを選びます。利用可能な固有の `RUSTFS_BUNDLE` を設定すると、拡張のバンドルIDには `.module` が付きます。
2. ホストの `com.apple.developer.fskit.mount` と拡張の `com.apple.developer.fskit.fsmodule` を認可したプロビジョニングプロファイルで署名します。ホストの署名には、利用者が選択したディレクトリへの読み書き権限 `com.apple.security.files.user-selected.read-write` も含めます。 [AppleのマウントAPI](https://developer.apple.com/documentation/fskit/fsclient/mountsinglevolume%28resource%3Abundleid%3Aoptions%3Acompletionhandler%3A%29) · [Appleの署名プロファイル解説](https://developer.apple.com/documentation/technotes/tn3125-inside-code-signing-provisioning-profiles)
3. 作業ディレクトリで以下を実行し、表示された専用ディレクトリの場所を控えます。

   ```sh
   cargo build --locked
   fixture=$(mktemp -d "$PWD/target/fskit-xattr.XXXXXX")
   target/debug/backend-reference demo "$fixture/volume"
   printf '%s\n' "$fixture/volume"
   ```

4. XcodeからRustFSKitホストを起動します。メニューの「ファイルシステム機能拡張…」から拡張を有効にし、「読み書きでマウント（実験機能）…」で手順3のディレクトリを選択します。Finderで開かれたボリュームのパスを使います。

## バイナリ値の操作

以下の `mountpoint` に実際のマウントパスを設定します。作成したファイル名は再マウント試験で使います。

```sh
mountpoint='/Volumes/実際のボリューム名'
attr='org.example.rustfskit.binary'
file=$(mktemp "$mountpoint/rustfskit-xattr.XXXXXX")
printf '%s\n' "${file##*/}"

/usr/bin/xattr -w -x "$attr" 0041FF005A "$file"
/usr/bin/xattr "$file" | grep -Fx "$attr"
/usr/bin/xattr -p -x "$attr" "$file" | tr -d '[:space:]'
/usr/bin/xattr -w -x "$attr" 00FE7F "$file"
/usr/bin/xattr -p -x "$attr" "$file" | tr -d '[:space:]'
```

最初の取得は `0041FF005A`、置換後の取得は `00FE7F` になります。16進文字の大文字と小文字は同じ値として扱います。

## 保持と読み取り専用の確認

1. メニューまたはFinderから正常に取り出し、同じディレクトリを今度は「読み取り専用でマウント…」で開きます。マウントパスが変わった場合は更新します。
2. 以下で一覧に属性名があり、値が `00FE7F` のままであることを確認します。読み取り専用のボリュームで設定は失敗し、再取得した値は同じです。

   ```sh
   file="$mountpoint/先ほど控えたファイル名"
   /usr/bin/xattr "$file" | grep -Fx "$attr"
   /usr/bin/xattr -p -x "$attr" "$file" | tr -d '[:space:]'
   /usr/bin/xattr -w -x "$attr" 01 "$file"
   /usr/bin/xattr -p -x "$attr" "$file" | tr -d '[:space:]'
   ```

3. 再び取り出し、読み書きでマウントします。`/usr/bin/xattr -d "$attr" "$file"` で削除し、`/usr/bin/xattr -p "$attr" "$file"` が失敗することを確認します。正常に取り出して再マウントし、属性が一覧に現れないことを確認します。
4. macOS・Xcodeのバージョン、書き込み・取得・一覧・削除の結果、読み取り専用で拒否された結果を記録します。今回の開発環境ではSwiftの結合試験とXcodeビルドを検証しています。署名済み実マウントの結果は実機で記録してください。
