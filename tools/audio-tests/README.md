# Native audio tests

This standalone crate imports the real `crates/larp-hle/src/modules/audio.rs`
and `larp-formats` codec, allowing the audio tests to run on 64-bit macOS or
Linux without the Windows renderer. Only HLE export registration, HRESULT
constants, and the optional diagnostic sleep are stand-ins. On Windows, use
`cargo test -p larp-hle modules::audio` in the main workspace instead.

From the repository root:

```sh
cargo test --locked --manifest-path tools/audio-tests/Cargo.toml --lib
LARP_VOICE_LOG=1 cargo test --locked --manifest-path tools/audio-tests/Cargo.toml --lib --features diagnostics
```

The concurrent decoder/mixer test must also run under ThreadSanitizer. An
ordinary passing progress test does not establish freedom from data races.
Use a supported target, for example `aarch64-apple-darwin` or
`x86_64-unknown-linux-gnu`, and instrument the standard library too:

```sh
rustup component add rust-src --toolchain nightly
RUSTFLAGS="-Zsanitizer=thread -Cforce-frame-pointers=yes" \
TSAN_OPTIONS="halt_on_error=1" \
cargo +nightly test -Zbuild-std --locked \
  --manifest-path tools/audio-tests/Cargo.toml --lib \
  --target aarch64-apple-darwin -- --test-threads=1
```

Repeat with `LARP_VOICE_LOG=1` and `--features diagnostics` to exercise
diagnostic context reads alongside concurrent mixer updates.
The explicit target keeps build scripts and proc macros uninstrumented;
`--lib` avoids unrelated doctest sanitizer ABI flags. The in-module tests
cover concurrent real XMA decoding and mixer reads, masked field updates,
live read-position rechecks, mixer progress without the voice mutex, voice
fairness, ring-offset wrapping, loops, carry, and input exhaustion/refill.

ThreadSanitizer reproduced the word-1 read/write race with the concurrent
test added to the original PR #515 patch (`ef7eab2b`). It reported no race
with the fix. Local validation used Rust 1.98.1 on aarch64 macOS with
`RUSTC_BOOTSTRAP=1` for the sanitizer/build-std flags: all 17 tests passed
normally and under ThreadSanitizer, both with and without diagnostics.
The real Windows x64 HLE crate and its tests also passed cross-compilation
checks with diagnostics enabled:

```sh
cargo xwin check --locked -p larp-hle --tests \
  --target x86_64-pc-windows-msvc --features diagnostics
```

These tests do not replace Windows gameplay testing of cutscenes, looping
audio and transitions.
