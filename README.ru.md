# fastboot-rs

**Реализация fastboot на чистом Rust для Windows, Linux и macOS — нативный WinUSB в Windows, nusb в Linux/macOS, один файл.**

[![CI](https://github.com/WUNELEZI1/fastboot-rs/actions/workflows/ci.yml/badge.svg)](https://github.com/WUNELEZI1/fastboot-rs/actions/workflows/ci.yml)
[![Rust](https://img.shields.io/badge/rust-nightly-orange.svg)](https://www.rust-lang.org/)
[![Platform](https://img.shields.io/badge/platform-Windows%20x86%20%7C%20x64%20%C2%B7%20Linux%20%C2%B7%20macOS-blue.svg)](#требования)
[![License](https://img.shields.io/badge/license-MIT-green.svg)](LICENSE)
[![Dependencies](https://img.shields.io/badge/dependencies-fs_toolkit%20%2B%20nusb-blue.svg)](#зависимости)
[![Tests](https://img.shields.io/badge/tests-22%20passing-success.svg)](#тестирование)

**Языки:** [English](README.md) · [简体中文](README.zh-CN.md) · Русский

---

## Зачем нужен fastboot-rs

Официальный `fastboot` поставляется в составе platform-tools. `fastboot-rs` — совместимая
замена, у которой **команды, опции, текст справки и формат вывода совпадают с официальным
инструментом дословно**, включая выравнивание по 51-й колонке и формулировку
`FAILED (remote: '...')`. При этом:

- **Один файл.** Около **458 КБ** (официальный android-tools-fastboot 34.0.4 — ~494 КБ).
- **Без сторонних crate из реестра в Windows; офлайн на всех платформах.** Вызовы Win32
  объявлены вручную в `src/winapi.rs` (`extern "system"`). Файловые системы и образы берутся из
  соседнего [fs_toolkit-rs](https://github.com/WUNELEZI1/fs_toolkit-rs); Linux/macOS
  дополнительно используют vendored `nusb`. При наличии `../fs_toolkit-rs` и `vendor/` сборка
  полностью офлайн.
- **Тонкий слой прошивки.** Win32 FFI, разбор CLI, слой ошибок, протокол fastboot, логика слотов
  и образов, сборка boot-образа и TCP/UDP-транспорты находятся здесь.

## Команды

Совпадают с официальным `fastboot --help`:

```
flashing:      update ZIP | flashall | flash PARTITION [FILENAME]
basics:        devices [-l] | getvar NAME | reboot [bootloader]
locking:       flashing lock|unlock|lock_critical|unlock_critical|get_unlock_ability
advanced:      erase | format[:FS_TYPE[:SIZE]] | set_active | oem | gsi wipe|disable
               wipe-super | create/delete/resize-logical-partition | snapshot-update
               fetch PARTITION OUT_FILE
boot image:    boot KERNEL [RAMDISK [SECOND]] | flash:raw PARTITION KERNEL [...]
Android Things: stage IN_FILE | get_staged OUT_FILE
```

Опции: `-w` / `-s SERIAL` / `-s tcp:HOST[:PORT]` / `-S SIZE[K|M|G]` / `--force` /
`--slot all|other` / `--set-active[=SLOT]` / `--skip-secondary` / `--skip-reboot` /
`--disable-verity` / `--disable-verification` / `--fs-options` / `--unbuffered` /
`--verbose,-v` / `--version` / `--help`, а также опции boot-образа: `--dtb / --cmdline / --base /
--kernel-offset / --ramdisk-offset / --tags-offset / --dtb-offset / --page-size /
--header-version / --os-version / --os-patch-level`.

Вывод `--help` дословно совпадает с официальным (проверено через `diff`).

## Совпадение поведения

| Сценарий | Поведение |
| --- | --- |
| Команда устройства без устройства | Печатает `< waiting for any device >` и ждёт (Ctrl-C прерывает) |
| `devices` без устройств | Молча, код возврата 0 |
| Вывод прошивки | `Sending 'boot' (4096 KB)` → 51-я колонка `OKAY [  0.123s]` → `Writing 'boot'` → `Finished. Total time: 0.579s` |
| Вывод при ошибке | `FAILED (remote: '...')` + `fastboot: error: Command failed` |
| Неизвестный код статуса | `FAILED (Device sent unknown status code: MORE)` без обёртки `remote:` |
| `boot` | Собирает boot-образ на хосте по семантике mkbootimg и отправляет `boot:<size>:0:0` |
| `reboot` / `reboot-*` / `continue` | Печатает метку шага, ждёт ответ и завершается с кодом 1 при `FAILED` или обрыве связи (AOSP `RawCommand`) |
| `update ZIP` | Поток как в AOSP: проверка `android-info.txt`, активация слота, отмена snapshot, фиксированный порядок образов, `super_empty.img` → `update-super` (fastbootd); по умолчанию `update.zip` |
| `format[:FS[:SIZE]]` | format на устройстве; иначе — минимальный собственный образ ext4/f2fs |
| `-s tcp:HOST[:PORT]` / `-s udp:HOST[:PORT]` | TCP обменивается «голым» `FB01`; UDP реализует протокол AOSP с query/init/ретрансмиссией |

## Быстрый старт

```bat
fastboot-rs.exe devices
fastboot-rs.exe flash boot boot.img
fastboot-rs.exe -s tcp:127.0.0.1:5554 getvar product
fastboot-rs.exe --slot all flash system system.img
```

## Архитектура

| Модуль | Назначение |
| --- | --- |
| `src/main.rs` | Точка входа, ручной разбор CLI и маршрутизация верхнего уровня |
| `src/commands.rs` | Диспетчеризация подкоманд и высокоуровневые сценарии (`flashall`, `update`, `-w`) |
| `src/flash.rs` | Примитивы прошивки, разрешение слотов/разделов, `parse_size`, правка флагов vbmeta |
| `src/device.rs` | Перечисление и подключение устройств (USB, `tcp:`/`udp:`) |
| `src/boot_image.rs` | Сборка boot-образа для `flash:raw` и кодирование версии/уровня патча ОС |
| `src/ui.rs` | Вспомогатели вывода в стиле AOSP (статус в колонке 51, формат `FAILED`) |
| `src/winapi.rs` | Собственные FFI Win32 (SetupAPI / WinUSB / kernel32) с проверками раскладки при компиляции |
| `src/usb/` | Бэкенды Windows WinUSB / `androidusb.sys` и Linux/macOS `nusb` (интерфейсы FF/42/03) |
| `src/fastboot_tcp.rs` | Fastboot over TCP: «голое» рукопожатие `FB01` и 8-байтовые big-endian кадры |
| зависимость `fs-toolkit` | Соседний [fs_toolkit-rs](https://github.com/WUNELEZI1/fs_toolkit-rs): sparse, bootimg, минимальные ext4/f2fs, zip/deflate, AVB, `android-info.txt` |

## Сборка

```bash
export RUSTUP_HOME=<workdir>/.rustup CARGO_HOME=<workdir>/.cargo

# Релизные цели (MSVC; MinGW не нужен)
cargo +nightly build --release --target x86_64-pc-windows-msvc
cargo +nightly build --release --target i686-pc-windows-msvc

# Цели GNU только для запуска тестов под wine из Linux
cargo +nightly build --release --target x86_64-pc-windows-gnu   # 64 бита
cargo +nightly build --release --target i686-pc-windows-gnu     # 32 бита
```

Бинарник импортирует только системные DLL: `kernel32`, `setupapi`, `winusb`, `cfgmgr32`, `ws2_32`.

### Зависимости

`fs-toolkit` берётся из соседнего `../fs_toolkit-rs`. В Windows других сторонних crate нет;
Linux/macOS дополнительно используют `nusb` с vendored зависимостями (без C-библиотек).

### Профиль release

```toml
[profile.release]
opt-level = "s"     # 458 КБ; "z" даёт 437 КБ, "-3" около 601 КБ
lto = "fat"
codegen-units = 1
panic = "abort"
strip = "symbols"
```

## Тестирование

```bash
cargo +nightly fmt --all -- --check
cargo +nightly clippy --target x86_64-pc-windows-gnu --all-targets --offline -- -D warnings
cargo +nightly test   --target x86_64-unknown-linux-gnu --offline   # 22 теста
```

`tests/parity/` сравнивает с официальным бинарником, используя минимальный fastboot-сервер,
точно реализующий официальное кадрирование:

```bash
python3 tests/parity/parity.py \
    --ref  /path/to/platform-tools/fastboot \
    --ours target/x86_64-pc-windows-gnu/release/fastboot-rs.exe \
    --wine wine
```

Проверяется дословное совпадение текста CLI и совпадение **действий с побочными эффектами**
(`download`, `flash`, `erase`, `boot`, `set_active`, `reboot`, логические разделы) по порядку,
содержимому и количеству. Текущий результат: **22/22**, из них 2 помечены `XFAIL`
(ожидаемые отличия ниже).

Тестирование на реальной прошивке выполняется на QEMU + U-Boot с TCP fastboot; вывод `getvar`
побайтно совпадает по 9 переменным.

CI (`.github/workflows/ci.yml`) включает: Linux fmt/clippy/юнит-тесты (`check`), нативные тесты
Windows (`windows-test`, включая `tests/tcp_e2e.rs` — реальный транспорт `tcp:` против
внутрипроцессного фейкового загрузчика), сборки Windows x64/x86 и e2e-задачу с U-Boot
(`u-boot-e2e`): `scripts/uboot-e2e.py` загружает U-Boot (с `TCP_FUNCTION_FASTBOOT`) в QEMU
`virt`, затем запускает `fastboot-rs.exe -s tcp:127.0.0.1:<port>` под Wine и проверяет `getvar`
и `continue`. Релизы по тегам по-прежнему выполняет только `release.yml` (сборка и публикация).

## Требования

- Windows 10/11 (x86/x64), Linux или macOS.
- Windows: интерфейс fastboot должен быть привязан к WinUSB (нативный быстрый путь), без внешних DLL.
- Linux: доступ к `/dev/bus/usb` (например, udev-правило `SUBSYSTEM=="usb", MODE="0660", GROUP="plugdev"`). macOS: дополнительных прав для USB не требуется.
- Устройство в режиме fastboot либо TCP/UDP-эндпоинт fastboot (`-s tcp:HOST[:PORT]` / `-s udp:HOST[:PORT]`).

## Известные ограничения

- `format` записывает минимальный префикс файловой системы, созданный локально; официальный
  вызывает `mke2fs` / `make_f2fs` из platform-tools. Действия на устройстве эквивалентны
  (download + flash), но размер download отличается (`XFAIL`).
- `--slot all` / `--slot other` не повторяют запросы `slot-count` / `has-slot`;
  последовательность действий совпадает с официальной.

## Лицензия

MIT — см. [LICENSE](LICENSE).
