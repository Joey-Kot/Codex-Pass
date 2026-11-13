# Hyper HTTP/2 upload cancellation

`hyper/` contains the build sources, Cargo manifest, README and MIT license from [hyper 1.12.0](https://crates.io/crates/hyper/1.12.0). The upstream revision is [7f67699](https://github.com/hyperium/hyper/tree/7f67699ce32d717081deb7018b4da7d679277ac0). The SHA-256 of the original crates.io archive is `2c3e324da4c95177d6291d4c8730197c0d1822f8a9766814a4a44fa5ab797c9c`.

Two source files differ from the archive. In `src/proto/h2/client.rs` a successful HTTP/2 response transfers the existing upload cancellation sender to the response body. In `src/body/incoming.rs` dropping that body signals the upload task. When the peer has stopped reading a large upload after sending response headers, the task can then reset its HTTP/2 stream and release both halves. Other streams on the connection keep running.

The regression tests in `src/proxy/transport.rs` exercise a real HTTP/2 connection to a local peer. Run `cargo test --locked early_h2` when updating or removing the patch.
