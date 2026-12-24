## Summary

<!-- What changed and why? -->

Closes #

## Type

- [ ] Bug fix (`fix(rust): ...`)
- [ ] Feature / device model (`feat(rust): ...`)
- [ ] Tests (`test: ...`)
- [ ] Documentation / tooling (`docs: ...`)

## How it was tested

```sh
cargo build --release
cargo test
# optional boot command + flags:
```

- Firmware model/region (if applicable):
- Result (`[LCD]`, `[CNT]`, exit status, screenshot path):

## Checklist

- [ ] Changes are limited to the emulator/device model (`rust-emulator/`), docs, or tests
- [ ] No firmware binaries, NAND dumps, secrets, or absolute machine-specific paths added
- [ ] No firmware code patching / RAM injection / fake-success shortcuts
- [ ] Temporary debug hooks are behind flags/env vars or removed
- [ ] Docs/README updated if flags or behavior changed
- [ ] `cargo build --release` passes and no new warnings were introduced
