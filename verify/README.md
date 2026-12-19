# Proofs

Lean 4 models of core logic, the properties proved of them, and a differential
test that ties each model to the Rust it describes.

The method: write a small model of one piece of the engine in Lean, prove what
the engine relies on it for, and compile the same definitions into an oracle.
A Rust test then sends thousands of random and malformed inputs to both the
oracle and the real code, and demands the same answer from each. The proof
makes a statement about the model; the test makes the model a description of
the code.

```console
$ just gate-verify
```

It runs `lake build` (every proof, and the axiom pins in `Drsg/Audit.lean`),
`lake env leanchecker Drsg` (the compiled proofs replayed through a second
kernel), and `cargo test -p dr-strange-core --test lean_keys` against the built
oracle. Lean comes from [elan](https://github.com/leanprover/elan), which reads
the version from `lean-toolchain`. No Mathlib: the proofs use Lean's core
library only.

## What is proved

`Drsg/Bytes.lean` and `Drsg/Prefix.lean`, `Drsg/Keys.lean`: the key layouts of
`crates/dr-strange-core/src/storage/keys.rs` and the scan bound in
`storage/engine.rs`.

| Theorem | What the engine relies on |
|---|---|
| `scan_range_iff_prefix` | The range `[p, prefix_successor(p))` holds exactly the keys that start with `p`. Every prefix scan and `delete_prefix` reads that range. |
| `be_lt_iff`, `unbe_be`, `be_unbe` | Big-endian integers: byte order is numeric order, and encoding and decoding undo each other. |
| `nodeKey_lt_iff`, `labelIdxKey_lt_iff`, `adjKey_lt_iff`, `historyKey_lt_iff` | Byte order of a key is the lexicographic order of its fields. |
| `plane_major` | Plane is the leading dimension: every key of a lower plane sorts first, whatever follows. |
| `parseNodeKey_nodeKey`, `parseAdjKey_adjKey`, `labelIdxNode_labelIdxKey`, `parseHistoryKey_historyKey` | Every parser reads back what its encoder wrote. |
| `nodeKey_of_parse`, `adjKey_of_parse` | A parser accepts only what the encoder writes, so two keys never read as one. |
| `adj_scan_exact`, `adj_prefix_sound`, `adj_typed_prefix_sound` | A node's adjacency scan, typed or not, returns exactly that node's entries. |
| `meta_families_disjoint` | No key of one meta-table family (the fixed names, `counters/`, `expiry/`, `hist:`, `vidx:`, `kidx:`, `dl:`, `dlr:`, `dt:`, `dtr:`) equals a key of another. |
| `parseDecl_declKey` | An index declaration whose label holds no NUL reads back as written. |
| `parseDecl_nul_label_misreads` | One whose label holds a NUL does not, which is why a declaration refuses such a label. |

## What is trusted

- **That the model is the code.** Nothing here proves it; `lean_keys` checks it
  on 50 000 inputs per run (`DRSG_LEAN_CASES`, `DRSG_LEAN_SEED` to replay),
  including edge values, mangled keys and noise. A disagreement names the
  request and both answers.
- **That `lexLt` is Rust's slice order.** It is defined to be: lexicographic,
  a proper prefix first.
- **That `validUtf8` is `String::from_utf8`.** The theorems take any validator;
  the oracle uses Lean's, and the test compares the two on every declaration
  it parses.
- **Lean's kernel and its three standard axioms** (`propext`,
  `Classical.choice`, `Quot.sound`), which `Drsg/Audit.lean` pins per theorem.
