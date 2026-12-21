.PHONY: test test-mac mac-project mac-build linux linux-test

test:
	cargo fmt --all -- --check
	cargo clippy --locked --all-targets -- -D warnings
	cargo test --locked
	cargo build --locked
	cmp reference/schema.sql docs/Rust-FSKit-Design-Kit/reference/schema.sql
	python3 docs/Rust-FSKit-Design-Kit/tests/test_model.py

test-mac: test
	cc -std=c11 -Wall -Wextra -Werror -Iinclude tests/abi.c target/debug/libfs_ffi.a -o target/abi
	xcrun swiftc -swift-version 5 -module-cache-path target/swift-cache -import-objc-header include/fs_core.h \
	    macos/Extension/Core.swift macos/Extension/Volume27.swift macos/Extension/FileSystem.swift \
	    tests/Bridge.swift target/debug/libfs_ffi.a -o target/bridge
	python3 tests/check_mac.py

mac-project:
	xcodegen generate --spec macos/project.yml

mac-build: mac-project
	xcodebuild -project macos/RustFSKit.xcodeproj -scheme RustFSKit -configuration Debug \
	    -derivedDataPath "$(CURDIR)/target/Xcode" CODE_SIGNING_ALLOWED=NO build
	test -x target/Xcode/Build/Products/Debug/RustFSKit.app/Contents/Extensions/RustFSModule.appex/Contents/MacOS/RustFSModule

linux:
	cargo build --release --locked
	$(CC) -std=c11 -Wall -Wextra -Werror -Iinclude crates/adapter-fuse3/main.c target/release/libfs_ffi.a \
	    $$(pkg-config --cflags --libs fuse3) -ldl -lm -o target/release/rustfs

linux-test:
	docker build -f crates/adapter-fuse3/Dockerfile -t rust-fskit-check .

# Runs only against temporary volumes inside the Linux VM.
.PHONY: linux-mount-test
linux-mount-test: linux-test
	docker run --rm --network none --device=/dev/fuse --cap-add SYS_ADMIN rust-fskit-check runuser -u nobody -- python3 tests/mount_linux.py

CRASH_CYCLES ?= 1000
.PHONY: linux-crash-test
linux-crash-test: linux-test
	docker run --rm --network none --device=/dev/fuse --cap-add SYS_ADMIN rust-fskit-check runuser -u nobody -- python3 tests/mount_linux_crash.py --cycles "$(CRASH_CYCLES)"
