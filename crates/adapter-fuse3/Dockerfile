FROM rust:1.100.0-bookworm
RUN apt-get update && apt-get install -y --no-install-recommends libfuse3-dev fuse3 pkg-config python3 && rm -rf /var/lib/apt/lists/*
WORKDIR /build
COPY . .
RUN cargo build --locked && cargo test --locked
RUN cc -std=c11 -Wall -Wextra -Werror -pthread -Iinclude crates/adapter-fuse3/main.c target/debug/libfs_ffi.a $(pkg-config --cflags --libs fuse3) -ldl -lm -o target/rustfs
RUN cc -DRUSTFS_TEST_READ_PAUSE -std=c11 -Wall -Wextra -Werror -pthread -Iinclude crates/adapter-fuse3/main.c target/debug/libfs_ffi.a $(pkg-config --cflags --libs fuse3) -ldl -lm -o target/rustfs-read-control
RUN cc -D_GNU_SOURCE -std=c11 -Wall -Wextra -Werror -Iinclude tests/abi.c target/debug/libfs_ffi.a -ldl -lpthread -lm -o target/abi && target/debug/backend-reference demo target/demo && target/abi target/demo
RUN cc -std=c11 -Wall -Wextra -Werror -pthread -Iinclude tests/fuse.c target/debug/libfs_ffi.a $(pkg-config --cflags --libs fuse3) -ldl -lm -o target/fuse-test && target/fuse-test
RUN target/abi target/demo --write


# Separate executable whose rename transaction can pause for an external SIGKILL.
RUN cargo build --locked -p fs-ffi --features mount-crash-injection --target-dir target/crash
RUN cc -std=c11 -Wall -Wextra -Werror -pthread -Iinclude crates/adapter-fuse3/main.c target/crash/debug/libfs_ffi.a $(pkg-config --cflags --libs fuse3) -ldl -lm -o target/rustfs-crash-test
