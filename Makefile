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
	xcrun clang -O2 -fobjc-arc -Wall -Wextra -Werror -c macos/Extension/BlockCompletion.m -o target/block-completion.o
	xcrun clang -fobjc-arc -Wall -Wextra -Werror -c tests/BlockCompletionTest.m -o target/block-completion-test.o
	xcrun swiftc -warnings-as-errors -swift-version 5 -module-cache-path target/swift-cache -import-objc-header tests/MacBridge.h \
	    macos/Extension/Core.swift macos/Extension/Volume27.swift macos/Extension/FileSystem.swift \
	    macos/Extension/WholeMediaObservation.swift macos/Extension/BlockTransfer.swift macos/Extension/BlockVolume27.swift \
	    tests/Bridge.swift tests/BlockTransferTest.swift tests/WholeMediaTest.swift tests/BlockRecognitionTest.swift \
	    target/block-completion.o target/block-completion-test.o target/debug/libfs_ffi.a -o target/bridge
	python3 tests/check_mac.py
	target/bridge --offload
	python3 tests/check_fat16_recognition.py
	xcrun swiftc -warnings-as-errors -swift-version 5 -module-cache-path target/swift-cache \
	    -import-objc-header macos/Host/Bridge.h macos/Host/MountRecord.swift tests/MountRecordTest.swift -o target/host-state-test
	target/host-state-test

mac-project:
	xcodegen generate --spec macos/project.yml

mac-build: mac-project
	xcodebuild -project macos/RustFSKit.xcodeproj -scheme RustFSKit -configuration Debug \
	    -derivedDataPath "$(CURDIR)/target/Xcode" CODE_SIGNING_ALLOWED=NO build
	test -x target/Xcode/Build/Products/Debug/RustFSKit.app/Contents/Extensions/RustFSModule.appex/Contents/MacOS/RustFSModule

linux:
	cargo build --release --locked
	$(CC) -std=c11 -Wall -Wextra -Werror -pthread -Iinclude crates/adapter-fuse3/main.c target/release/libfs_ffi.a \
	    $$(pkg-config --cflags --libs fuse3) -ldl -lm -o target/release/rustfs

linux-test:
	docker build -f crates/adapter-fuse3/Dockerfile -t rust-fskit-check .

# Runs only against temporary volumes inside the Linux VM.
.PHONY: linux-mount-test
linux-mount-test: linux-test
	docker run --rm --network none --device=/dev/fuse --cap-add SYS_ADMIN rust-fskit-check runuser -u nobody -- python3 tests/mount_linux.py
	docker run --rm --network none --device=/dev/fuse --cap-add SYS_ADMIN rust-fskit-check runuser -u nobody -- python3 tests/mount_control.py

CRASH_CYCLES ?= 1000
.PHONY: linux-crash-test
linux-crash-test: linux-test
	docker run --rm --network none --device=/dev/fuse --cap-add SYS_ADMIN rust-fskit-check runuser -u nobody -- python3 tests/mount_linux_crash.py --cycles "$(CRASH_CYCLES)"
