# Polonius borrow-checker policy

This project relies on the Polonius alpha borrow-checking analysis, which is
the default on the dated nightly pinned in `rust-toolchain.toml`
(nightly-2026-08-06 and later). No compiler flag is needed. Polonius accepts
borrow-returning control-flow patterns that non-lexical lifetimes (NLL) reject,
allowing internal APIs to model borrowing directly.

## Compiler contract

The pinned nightly must be dated 2026-08-06 or later; generating the project
with an earlier `rust_nightly_date` while Polonius is enabled is refused. The
analysis comes from the toolchain, so Cargo, rust-analyzer, the Makefile and CI
all use it without configuration, and an inherited `RUSTFLAGS` value keeps it
unless the value explicitly selects another checker. A moving channel name is
not evidence of which checker ran, so keep the dated pin.

Release builds keep Polonius. The application release workflow selects the same
dated nightly as development, so source that requires the borrow-checker
analysis can be tagged and released unchanged. The nightly development flag
(`-Zthreads=8`) and `mold` are still cleared: a release artefact carries only
the flags its source needs. Verify every borrow-sensitive change under the
supported nightly configuration before tagging.

Source builds performed outside this repository, including registry installs,
do not inherit its toolchain or Cargo configuration. If this crate later ships
Polonius-only source through a registry, its installation instructions must
name the pinned nightly, or direct users to pre-built artefacts.

## Borrow-centric design

- Prefer lookup and get-or-create APIs that return references.
- Clone keys only on insertion, not on successful lookup.
- Build owned error context only in the failure branch where it escapes.
- Reserve ids and indexes for persistent or cross-boundary identity, not as
  substitutes for references.
- Remember that Polonius changes lifetime analysis, not aliasing: simultaneous
  mutable borrows, borrows across suspension points, lock-guard lifetimes, and
  thread boundaries remain real constraints.

## Audit tags

Use one of these greppable tags when a borrow-sensitive design needs its
classification preserved:

- `POLONIUS(case-3)` marks code verified to require the Polonius analysis.
- `POLONIUS-CANDIDATE(pattern)` marks an NLL workaround awaiting a verified
  borrow-centric rewrite.
- `POLONIUS-REFUSED(constraint)` records why an owned form remains necessary,
  such as `aliasing`, `suspension-point`, `lock-boundary`, or `id-is-data`.

Record verified sites below so later reviews start from evidence rather than
re-running the same analysis.

| Site     | Classification            | Verified nightly     | Notes                                             |
| -------- | ------------------------- | -------------------- | ------------------------------------------------- |
| None yet | Initial generated project | `nightly-2026-12-17` | Add rows as borrow-sensitive APIs are introduced. |

## Verification

For each borrow-sensitive change, first run the supported configuration:

```sh
make typecheck
make test
```

Then classify the changed form under plain NLL by building it with stable
Cargo, which has no Polonius analysis and no nightly flags:

```sh
RUSTFLAGS= cargo +stable check --all-targets --all-features
```

A borrow-checker error at the changed form, which the supported build accepts,
establishes that the design genuinely requires Polonius; it does not make the
supported build invalid. Treat any other stable failure, such as a
`#![feature]` attribute, a dependency or a compiler-version error, as
inconclusive. Run the complete behavioural suite under the normal configuration.
