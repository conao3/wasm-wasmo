# AGENTS.md

Contributor and coding-agent guide for `conao3/wasm-wasmo`. Keep all source code, comments, error messages, commit messages, and documentation in English.

## Environment and Verification Commands

All toolchains (Rust with `wasm32-unknown-unknown`, Go, Node.js 22, Bun, JDK 17 + Maven, .NET 8 SDK, Python 3 + boto3/pytest/wasmtime/ruff, Ruby 3 + Bundler/RuboCop, `actionlint`, `shellcheck`, `jq`, `cargo-deny`, `uv`, Lean 4) are provided by the Nix dev shell:

```sh
nix develop --command make lint
nix develop --command make test
```

Individual `Makefile` targets:

- `make wasm`: builds `target/wasm32-unknown-unknown/release/wasmo_wasm.wasm` and copies it to `go/wasmo.wasm`, `js/wasmo.wasm`, `jvm/wasmo.wasm`, `dotnet/wasmo.wasm`, `python/src/wasmo/wasmo.wasm`, and `ruby/lib/wasmo/wasmo.wasm`.
- `make test-rust`: runs `cargo test --workspace` (unit tests, 19 service integration suites, `proptest_parsers`, `conformance`, and `parity`).
- `make test-go`: runs `make wasm` then `cd go && CGO_ENABLED=0 go test ./...`. Run `cd go && go test -race ./...` (requires cgo) separately when touching Go concurrency or lifecycle code.
- `make test-js`: runs `make wasm`, `npm run build`, `npm test` (Node.js `node:test`), and `npm run test:bun` (Bun).
- `make test-jvm`: runs `make wasm` and `cd jvm && mvn -B -q verify` (compiles `wasmo.wasm` to JVM bytecode via Chicory and runs JUnit 5).
- `make test-dotnet`: runs `make wasm` and `cd dotnet && dotnet test -c Release`.
- `make test-python`: runs `make wasm` and `cd python && python -m pytest`.
- `make test-ruby`: runs `make wasm` and `cd ruby && bundle exec rake test`.
- `make bench`: prints adapter latency medians for JavaScript, JVM, .NET, Python, and Ruby (`make bench-<language>` runs one). `make test` does not run them.
- `make lint`: includes `scripts/check-actions.sh` (every action pinned to a commit and equal to `.github/workflows/actions.lock`) and `cargo deny check bans licenses sources` (`deny.toml`).
- `make audit`: runs `cargo deny check advisories`, which downloads the RustSec database.
- `make formal`: builds the Lean proofs in `formal/`. When you change `page_bounds`, `paginate_slice`, the `codec/time.rs` splitting, the CIDR masks in `services/pattern.rs`, or `waiters.rs`, update the matching file (see `formal/README.md`).
- `make fmt`: formats all 7 codebases (`cargo fmt`, `gofmt`, `prettier`, `spotless:apply`, `dotnet format`, `ruff`, `rubocop -a`).
- `make check-version` / `make version`: runs `scripts/version.sh check` or `scripts/version.sh set`.
- `make dist` (and `dist-js`, `dist-jvm`, `dist-dotnet`, `dist-python`, `dist-ruby`, `dist-go`): packs release artifacts and `dist/SHA256SUMS`.

`nix build` builds the module and `nix flake check` runs the Rust tests and the proofs. `rust-toolchain.toml` is the single place for the Rust toolchain version; keep `rust-version` in `Cargo.toml` equal to its minor version.

`WASMO_WASM=/abs/path/to/wasmo.wasm` overrides the WebAssembly binary source in `make wasm`, `make test-*`, and `make dist-*` so adapter tests can run against a prebuilt `.wasm` without invoking Cargo.

On shared hosts, bound build and test parallelism (`nice -n 10`, `CARGO_BUILD_JOBS=2`, `-- --test-threads=2`, `GOMAXPROCS=2`).

## Conformance and Parity Ratchets

- **Botocore protocol conformance** (`crates/wasmo-core/tests/conformance.rs`): replays `vendor/botocore-protocol-tests` across `query`, `ec2`, `json`, `rest-json`, `rest-xml`, and `smithy-rpc-v2-cbor`. Passing IDs live in `crates/wasmo-core/tests/conformance-passing.txt`; known client-only gaps live in `crates/wasmo-core/tests/conformance-gaps.txt`.
- **AWS service parity** (`crates/wasmo-core/tests/parity.rs`): replays real-AWS fixtures from `vendor/parity-fixtures`. Passing IDs live in `crates/wasmo-core/tests/parity-passing.txt`; known mock limitations live in `crates/wasmo-core/tests/parity-gaps.txt`.

Both test suites enforce **bidirectional `assert!` ratchets**:
1. Zero regressions: every ID in `*-passing.txt` must continue to pass, and no unrecorded non-gap test may fail.
2. Zero stale gaps: `passing.intersection(&gaps)` must be empty, and `passing == expected` must hold exactly.

When a fix makes a previously gapped case pass, delete that ID from `*-gaps.txt` and rerun with `UPDATE_CONFORMANCE=1` or `UPDATE_PARITY=1` to update `*-passing.txt` in the same commit. Use `CONFORMANCE_SHOW=<substr>` or `PARITY_SHOW=<substr>` to inspect failure diagnostics.

## Hard Target and Runtime Constraints

- **No WASI**: `crates/wasmo-wasm` targets bare `wasm32-unknown-unknown`. Never add WASI dependencies, filesystem/network syscalls, or `std::time::SystemTime::now()` inside `wasmo-core` or `wasmo-wasm` (use `Env::now_ms` and `Env::random_fill`).
- **32-bit `wasm32` `usize`**: `usize` is 32-bit inside `wasmo.wasm` even though native `cargo test` runs on 64-bit hosts. Never cast untrusted `i64`/`u64` limits or offsets with `as usize`; use `usize::try_from` and `crate::service::{clamp_limit, page_bounds, paginate_slice}` with saturating arithmetic.
- **Chicory 64 KB JVM method limit and no SIMD**: `jvm/` compiles `wasmo.wasm` ahead-of-time into JVM `.class` methods using Chicory (`com.dylibso.chicory:chicory-maven-plugin`). The JVM classfile format rejects any single method exceeding 64 KB of bytecode, and Chicory AOT requires Wasm SIMD to stay disabled. Keep large Rust `match` dispatchers split into helper functions so individual compiled methods stay comfortably below ~45 KB, and never enable `+simd128`.
- **Pure-Go adapter (`CGO_ENABLED=0`)**: `go/` uses `wazero` and must build and pass `CGO_ENABLED=0 go test ./...` without cgo.

## WebAssembly ABI Contract

`crates/wasmo-wasm/src/lib.rs` defines the sole boundary between `wasmo-core` and all 6 language adapters:

- **Host imports (`"wasmo"` module)**:
  - `now_ms() -> f64`: epoch milliseconds on the mock's clock, which is the wall clock plus the offset the adapter keeps for `advance` / `setTime`. A reset sets the offset to 0.
  - `random_fill(ptr: u32, len: u32)`: fills guest memory `[ptr..ptr+len]` with random bytes.
  - `invoke(meta_ptr: u32, meta_len: u32, payload_ptr: u32, payload_len: u32)`: announces a Lambda invocation. Both buffers remain owned by the guest and are freed when `invoke` returns; the host must copy `meta` and `payload` immediately and **must never re-enter** `wasmo_handle`, `wasmo_complete`, `wasmo_alloc`, or `wasmo_free` from inside `invoke`.
- **Guest exports**:
  - `wasmo_alloc(len: usize) -> *mut u8` and `wasmo_free(ptr: *mut u8, len: usize)`: guest heap allocation for linear-memory buffers (`len == 0` is a no-op returning an aligned dangling pointer).
  - `wasmo_handle(meta_ptr, meta_len, body_ptr, body_len) -> u64`: takes ownership of both input buffers, runs the HTTP request, and returns `(ptr << 32) | len` for a response frame (`u32` big-endian meta length + JSON meta + raw body) that the host must free with `wasmo_free`.
  - `wasmo_complete(meta_ptr, meta_len, payload_ptr, payload_len) -> u64`: takes ownership of both input buffers, settles one queued Lambda invocation (or cancels/polls an await token), and returns `0` or `(ptr << 32) | len` of the settled response frame.
- **Adapter safety invariants**:
  - **Two-step input allocation**: if `put(meta)` succeeds and `put(body)` fails, the adapter must call `wasmo_free(meta_ptr, meta.len)` before propagating the error.
  - **Trap poisoning**: `wasmo-wasm` compiles with `panic = "abort"` and borrows `EMULATOR` via `try_borrow_mut()`. If a Wasm trap ever occurs, the adapter records a `poisoned` error on that instance and rejects subsequent calls on it cleanly.
  - **Await token correlation (`await` / `cancelAwait`)**: when a response frame's JSON header contains `{"await": "<token>"}`, the adapter passes `"await": "<token>"` on each `wasmo_complete` call so concurrent completions on a shared `Mock` never wake another caller's waiter. If a handler loop aborts early (cancellation, mid-handler `reset`/`close`, or exhausted queue), the adapter sends `"cancelAwait": "<token>"` (when the instance is still live) to release orphaned waiters in `Emulator`.
  - **Same controls everywhere**: every adapter has reset, advance, and set-time with the same semantics. A reset swaps the instance, clears the poisoned error, keeps registered handlers, and makes in-flight requests fail with `reset during invocation`; all controls fail on a closed mock.
  - **Handler deadlines**: the remaining time a handler sees is `timeoutSeconds` counted from its start on the wall clock, because `deadlineMs` is on the mock's clock.
  - **Handler exceptions**: adapters must catch test-framework assertion failures as well as standard exceptions (`Throwable` in Java, `BaseException` in Python, `Exception` in Ruby, `recover()` in Go), reporting them to `wasmo_complete` as function errors before re-raising fatal VM/signal exits so SQS/stream event source mappings never wedge `in_flight`.

## Adding a New Emulated Service

1. Add the upstream service model JSON to `vendor/aws-models/<service>.json` and record its source in `vendor/PROVENANCE.md`.
2. Add `"<service>"` to `MODELS` in `crates/wasmo-core/build.rs` (build script strips documentation keys into `OUT_DIR/models`).
3. Implement `crate::service::Service` (its `name()` is the service ID) under `crates/wasmo-core/src/services/<service>` and register the service in `services::others()` in `crates/wasmo-core/src/services/mod.rs`. Services are looked up through `registry::Services` by name, signing name, or ARN service; `protocol::Protocol` selects the codec.
4. Add Rust integration tests in `crates/wasmo-core/tests/<service>.rs`, update `conformance` / `parity` lists if needed, and add at least one end-to-end SDK test in each of the 6 language adapters (`go/`, `js/test/`, `jvm/src/test/`, `dotnet/test/Wasmo.Tests/`, `python/tests/`, `ruby/test/`).

## Versioning and Generated Artifacts

- `VERSION` is the single version file. Always update package manifests via `scripts/version.sh set` (`make version`) and verify with `scripts/version.sh check` (`Cargo.toml`, `Cargo.lock`, `js/package.json`, `js/package-lock.json`, `jvm/pom.xml`, `dotnet/src/Wasmo/Wasmo.csproj`, `python/pyproject.toml`, `python/uv.lock`, `ruby/wasmo.gemspec`, `ruby/Gemfile.lock`, and the Maven `<version>` snippet in `README.md`).
- **Never commit `wasmo.wasm` or `dist/`**: all `*/wasmo.wasm` paths are gitignored build outputs (`scripts/go-release.sh` embeds `go/wasmo.wasm` exclusively on detached `go/v<VERSION>` release commits).
- **Package names**: every package is named `wasmo` in lowercase, except the NuGet package and .NET namespace `Wasmo`, which follow the PascalCase convention of .NET.
- **Actions**: write `uses: owner/repo@<commit> # vX.Y.Z`. After changing one, run `gh actions-lock` to regenerate `.github/workflows/actions.lock`, then `scripts/check-actions.sh`.
- **Python test dependencies**: `python/uv.lock` pins them for CI. Run `cd python && uv lock` after changing `python/pyproject.toml`.
