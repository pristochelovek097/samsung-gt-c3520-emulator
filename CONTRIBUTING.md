# Contributing to the Samsung GT-C3520 / PNX4910 emulator

Thanks for considering a contribution! This project is an early-stage
clean-room emulator of the Samsung GT-C3520 feature phone. We need pull
requests, not just stars: CPU correctness fixes, device models, tests,
documentation, and careful reverse-engineering notes.

Russian and English are both welcome in issues, PRs, and commit messages.

## Quick start

```sh
git clone git@github.com:pristochelovek097/samsung-gt-c3520-emulator.git
cd samsung-gt-c3520-emulator/rust-emulator
cargo build --release
cargo test
```

You do **not** need a phone or firmware dump for many tasks (CPU tests, QMDC
unit tests, CLI/docs cleanup, removing compiler warnings). For boot-related
work, put your own firmware dump in `firmware/C3520XELJ1/` (ignored by git).
Never upload firmware, ROMs, or proprietary NAND dumps to the repository or
issues.

## Good places to start

Browse the open [`good first issue`](https://github.com/pristochelovek097/samsung-gt-c3520-emulator/issues?q=is%3Aissue+is%3Aopen+label%3A%22good+first+issue%22)
and [`help wanted`](https://github.com/pristochelovek097/samsung-gt-c3520-emulator/issues?q=is%3Aissue+is%3Aopen+label%3A%22help+wanted%22)
labels. Comment on the issue to claim it so we don't duplicate work.

High-value areas right now:

1. **CPU tests** — add regression tests for ARM/Thumb instruction semantics
   (especially flags, shifts, loads/stores) in `src/arm.rs`.
2. **QMDC tests** — known-vector tests for `.cla` unpacking in `src/qmdc.rs`.
3. **LCD/DMA boot path** — find the legitimate trigger for the full-frame
   transfer so `pixels=76800` is produced on a real boot.
4. **Filesystem / NAND** — investigate `Couldn't find FS TYPE` and the PMG
   pass; verify EFSPARTI/BML mapping.
5. **Docs & DX** — remove warnings, document flags, add trace examples and
   reproducible test cases.

## Architecture / where to look

| File | Responsibility |
| --- | --- |
| `rust-emulator/src/arm.rs` | ARM926EJ-S CPU, Thumb decoder, CP15/MMU/TCM, IRQ/WFI |
| `rust-emulator/src/memory.rs` | Memory map, MMIO devices, timers, DMA, OST/KPC/PMU |
| `rust-emulator/src/nand.rs` | NAND controller, `.ptt`/`.cla`/`.smd`, EFSPARTI/BML |
| `rust-emulator/src/lcd.rs` | LCD controller, RGB565 framebuffer, PNG output |
| `rust-emulator/src/qmdc.rs` | QMDC/QMDU `.cla` unpacker |
| `rust-emulator/src/main.rs` | CLI, image loading, runtime diagnostics |
| `docs/QMDC-ANALYSIS.md` | Detailed reverse-engineering journal and findings |

## Coding rules

- Work on the **device/emulator model only**. Do not patch firmware code, do
  not inject RAM values or pointers to fake success, and do not add hardcoded
  addresses unless they are part of a documented device model/MMIO map.
- Keep debug/probe hooks behind explicit CLI flags or environment variables,
  and remove temporary instrumentation from PRs when it is no longer needed.
- Never commit absolute machine-specific paths (`/home/...`, `/tmp/...`) or
  firmware files.
- Prefer small, focused PRs with tests where practical. Avoid unrelated
  refactors in the same PR.
- Match the existing code style; avoid adding new compiler warnings.
- New source files need a short module comment explaining the modeled device
  or algorithm.

## Commit and PR conventions

- Commit style follows the history: `fix(rust): ...`, `feat(rust): ...`,
  `docs: ...`, `test: ...`.
- One logical change per PR. Reference the issue (`Closes #123`).
- Fill in the PR template: what changed, how it was tested, flags used, and
  before/after logs or screenshots for LCD/trace changes.
- State the firmware model/version and commit hash for any boot trace.
- For large or experimental work, open a draft PR early so we can discuss the
  direction before you spend too much time.

## Reporting bugs

Use the issue templates. Include:

- emulator commit hash, OS, Rust version;
- exact command line, flags, and relevant env vars;
- expected vs actual behavior;
- last `[CNT]`/`[LCD]`/error lines (short excerpts only);
- a minimal reproducer if possible.

Do **not** attach proprietary firmware, `.cla`/`.smd` files, or full dumps.
If a trace requires a specific firmware image, describe the model/region and
the function addresses instead.

## Review and licensing

- Maintainer review is best-effort; small PRs usually get feedback faster.
- Be respectful and constructive; see `CODE_OF_CONDUCT.md`.
- By submitting a contribution you agree it is licensed under the MIT License
  (see `LICENSE`). No CLA is required.
