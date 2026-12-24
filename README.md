# Samsung GT-C3520 / PNX4910 emulator

[![CI](https://github.com/pristochelovek097/samsung-gt-c3520-emulator/actions/workflows/ci.yml/badge.svg)](https://github.com/pristochelovek097/samsung-gt-c3520-emulator/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![PRs Welcome](https://img.shields.io/badge/PRs-welcome-brightgreen.svg)](CONTRIBUTING.md)
[![good first issues](https://img.shields.io/github/issues/pristochelovek097/samsung-gt-c3520-emulator/good%20first%20issue?label=good%20first%20issues&color=7057ff)](https://github.com/pristochelovek097/samsung-gt-c3520-emulator/issues?q=is%3Aissue+is%3Aopen+label%3A%22good+first+issue%22)

Экспериментальный эмулятор телефона Samsung GT-C3520 (PNX4910) на Rust:
ARM926EJ-S (ARMv5TE/Thumb), CP15/MMU/TCM, NAND, QMDC-распаковщик `.cla`,
LCD 240×320 RGB565 и device-модели периферии.

**Статус:** ранний WIP. CPU, память, NAND и QMDC работают; прошивка проходит
инициализацию и PMG-обработку, но реальный кадр UI ещё не получен. Нужна помощь
с LCD/DMA и post-boot планировщиком.

## Быстрый старт

```sh
# Нужен собственный дамп прошивки (в репозиторий он не входит):
#   firmware/C3520XELJ1/...
cd rust-emulator
cargo build --release
./target/release/arm9 ../firmware/C3520XELJ1 20000000 quiet --from-main --boot-workarounds
```

Кадры и дампы пишутся в `out/` (создаётся автоматически).

## Логи

Реальные фрагменты трейсов (40M и 20M инструкций):

![40M boot trace](docs/screenshots/boot-trace-40m.png)

![PMG pass and firmware logs](docs/screenshots/pmg-pass-20m.png)

## Структура

- `rust-emulator/` — эмулятор; подробности в [`rust-emulator/README.md`](rust-emulator/README.md).
- `docs/QMDC-ANALYSIS.md` — журнал реверс-инжиниринга прошивки и устройства.
- `CONTRIBUTING.md` — как собрать, что писать и как открыть PR.

## Участие

Проект открыт для контрибьюторов: нужны тесты CPU/QMDC, device-модели,
разбор загрузки, документация и баг-репорты. Смотри
[`good first issue`](https://github.com/pristochelovek097/samsung-gt-c3520-emulator/issues?q=is%3Aissue+is%3Aopen+label%3A%22good+first+issue%22)
и [`help wanted`](https://github.com/pristochelovek097/samsung-gt-c3520-emulator/issues?q=is%3Aissue+is%3Aopen+label%3A%22help+wanted%22).
Перед PR прочитай [`CONTRIBUTING.md`](CONTRIBUTING.md).

## English

Experimental Rust emulator of the Samsung GT-C3520 (PNX4910): ARM926EJ-S
(ARMv5TE + Thumb), CP15/MMU/TCM, NAND, QMDC `.cla` unpacker, 240×320 RGB565
LCD model. Early WIP: boot reaches firmware init/PMG stage, real UI frame is
still missing. Contributions are very welcome — see [`CONTRIBUTING.md`](CONTRIBUTING.md).

## Лицензия

[MIT](LICENSE). Прошивка и дампы устройств в репозитории не распространяются.
