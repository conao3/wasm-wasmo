# Formal proofs

Lean 4 proofs about the arithmetic and state rules that `wasmo-core` relies on. The Lean definitions are models written by hand from the Rust code, not generated from it: a proof covers the model, and the Rust tests in the last column check the code against the same property.

| File | Rust code | Proved | Rust tests |
| --- | --- | --- | --- |
| `Wasmo/Pagination.lean` | `clamp_limit`, `page_bounds`, `paginate_slice` in `src/service.rs` | With a 32-bit `usize`, slices stay in bounds, every page moves forward, and pages neither skip nor repeat an item | property tests in `src/service.rs` |
| `Wasmo/Time.lean` | the splitting of epoch milliseconds in `src/codec/time.rs` | Every field stays in its range, rounding up to a whole second carries, and later times format to later fields | property tests in `tests/proptest_parsers.rs` |
| `Wasmo/Cidr.lean` | `mask_v4`, `mask_v6` in `src/services/pattern.rs` | A network matches exactly the addresses that share its prefix, including `/0` and `/32` | property tests in `src/services/pattern.rs` |
| `Wasmo/Waiters.lean` | `Waiters` in `src/waiters.rs` | A token is waiting, ready, delivered, or cancelled, never 2 of them; a response is delivered at most once; one token never affects another | property tests in `src/waiters.rs` |

`src` and `tests` are in `crates/wasmo-core`. The proofs use only the Lean core library. From the repository root:

```sh
nix develop --command make formal
```

`nix flake check` builds them too.
