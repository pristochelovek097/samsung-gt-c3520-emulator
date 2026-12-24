# rust-emulator — PNX4910 / Samsung GT-C3520

ARM926EJ-S (ARMv5TE + Thumb) + CP15/MMU/TCM, NAND-контроллер, QMDC/QMDU
распаковщик `.cla`, LCD 240×320 RGB565, device-модели периферии и
диагностические трейсы. Журнал разбора — [`../docs/QMDC-ANALYSIS.md`](../docs/QMDC-ANALYSIS.md).

## Сборка и запуск

```sh
cargo build --release
./target/release/arm9 <firmware_dir> <instructions> [quiet] [flags]
# пример:
./target/release/arm9 ../firmware/C3520XELJ1 20000000 quiet --from-main --boot-workarounds
```

`firmware_dir` — каталог с `C3520XFLJ1_BIN/` и `.ptt`/`.smd` собственного
дампа прошивки. Если аргумент не задан, используется `firmware/C3520XELJ1`.

Флаги: `--from-main`, `--start-root`, `--boot-workarounds` (модель NAND/DMA/BML),
`--gui`, `--skip-log`, `--trace-mmio`, `--trace-all`, `--strict-mmu`,
`--mmio-trace=START:END`, `--valtrace=LO:HI`, `--addrtrace=LO:HI`,
`--timer-irq` (диагностика). Результаты (`bootscreen.png`,
`bootscreen_rust.png`, дампы) пишутся в `out/`.

## Модули

- `src/arm.rs` — CPU ARM/Thumb, CP15/MMU/TCM, IRQ/WFI, TLB.
- `src/memory.rs` — MMIO, ITCM/DTCM, SDRAM, таймеры, DMA, OST/KPC/PMU.
- `src/nand.rs` — NAND-контроллер, `.ptt`/`.cla`/`.smd`, EFSPARTI/BML.
- `src/lcd.rs` — LCD-контроллер, RGB565-кадр и PNG.
- `src/qmdc.rs` — QMDC/QMDU-распаковщик `.cla`.
- `src/main.rs` — CLI, загрузка образов и диагностика.

## Статус

Ранний WIP: прошивка доходит до инициализации и PMG-прохода, реальный кадр UI
пока не формируется. Список задач и правила PR — в [`../CONTRIBUTING.md`](../CONTRIBUTING.md).
