# Rust host and AWS parity fixtures

Run from the repository root with the pinned Rust toolchain and the
`wasm32-unknown-unknown` target. Cache dependencies once with `cargo fetch --locked`.

```sh
cargo test --offline --locked -p wasmo-host
cargo build --offline --release --target wasm32-unknown-unknown -p wasmo-wasm
cargo run --offline -p wasmo-host --example parity -- parity/aws.json
```

The tests build the guest offline. To use a prebuilt module for both tests and
the runner, set `WASMO_WASM` to its absolute path. The runner defaults to
`target/wasm32-unknown-unknown/release/wasmo_wasm.wasm`.

## Rust API

Use `wasmo-host` as a path dependency from `crates/wasmo-host`. Pass bytes
from a trusted wasmo module to each test's mock.

```rust
use wasmo_host::{Mock, Request};

fn check(wasm: &[u8]) -> wasmo_host::Result<()> {
    let mut mock = Mock::new(wasm)?;
    mock.send(Request::aws("s3", "PUT", "/test-bucket"))?;
    mock.send(Request::aws("s3", "PUT", "/test-bucket/key").body([0, 255]))?;
    let response = mock.send(Request::aws("s3", "GET", "/test-bucket/key"))?;
    assert_eq!(response.status, 200);
    assert_eq!(response.body, [0, 255]);
    Ok(())
}
```

`Request::aws` sets a dummy authorization header for the default account in
`us-east-1`. Use `Request::new` and `.header(name, value)` for custom requests.
HTTP errors are responses. A Wasm trap returns an error and requires `reset()`.

Each mock owns its guest memory and clock. `set_time(epoch_ms)` and
`advance(milliseconds)` adjust a running clock. `reset()` starts a fresh guest
at wall time and keeps registered handlers. `close()` releases the guest permanently.
Lambda handlers run synchronously outside the guest and can call the same mock.

```rust
mock.register_function("echo", |_mock, event| Ok(event.payload.clone()))?;
```

Return `Err(String)` to report a function error. The adapter also reports
unwinding panics as function errors. Aborting panics terminate the process.

## HTTP replay

Start a disposable HTTP emulator with empty state, then supply its origin.

```sh
cargo run --offline -p wasmo-host --example parity -- parity/aws.json http://127.0.0.1:4566
```

The HTTP mode sends the same requests directly to the given origin without
redirects or proxies. It uses test credentials and leaves created resources
on the server. Use a fresh target for each run.

## Fixture format

[aws.json](aws.json) is a nonempty array of named cases. Cases run in order
against one mock or HTTP origin. The first failure exits nonzero with its case name.

- `request` requires `service`, `method` and a `path` starting with `/`, including
  any encoded query. Optional `headers` map names to strings. Supply a text
  `body` or a JSON object in `json`. Omit both for an empty body.
- `expect.status` is required, including for AWS errors. Optional `headers`
  check exact values by case-insensitive name. `body` checks exact UTF-8 bytes
  and `contains` checks a substring such as an XML error code.
- `expect.fields` maps JSON Pointers to exact JSON values. Use an empty pointer
  to compare the complete JSON document. A missing field fails even if the
  expected value is null. Omit volatile fields such as request IDs.
