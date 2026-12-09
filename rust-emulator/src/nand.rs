//! Виртуальный NAND-контроллер 0x7D800000 (карта .ptt), 1-в-1 порт NandController.java.
use std::collections::HashMap;
use std::fs;
use std::path::Path;

pub const BASE: u32 = 0x7D80_0000;

pub struct NandController {
    sparse: Vec<(u32, Vec<u8>)>,
    fifo: [u8; 2112],
    command: u32,
    column: u32,
    row: u32,
    fifo_pos: usize,
    status14: u32,
    /// Активная PIO-передача: число байт, ещё доступных в FIFO.
    pub pio_remaining: usize,
    /// Операция завершена: бит 9 (0x200) статуса 0x7400202C.
    pub pio_done: bool,
    pub irq_pending: bool,
    pub active: bool,
    pub irq_delay: u32,
    /// IRQ src=17 доставлен: статус 0x7400202C временно отдаёт биты 9+10.
    pub irq_servicing: bool,
    nand_cmd: u8,
    id_idx: usize,
    /// Реальный образ NAND из .smd: страницы 2048 байт + 64 байта OOB.
    smd_pages: Vec<[u8; 2048]>,
    smd_spare: Vec<[u8; 64]>,
    smd_count: usize,
    /// EFSPARTI: (phys_start, num_blocks, packed_start) для 12 разделов.
    efsparti: Vec<(u32, u32, u32)>,
    /// Диапазоны, загруженные из .cla (упакованные образы разделов).
    cla_ranges: Vec<(u32, u32)>,
    /// FAT-образы пользовательских томов FS_1..4, положенные по смещениям .ptt
    /// (a=0x1320000, b=0x3F60000, c=0x5460000, d=0x6E00000).
    fs_ranges: Vec<(u32, Vec<u8>)>,
}

impl NandController {
    pub fn new(dir: &str) -> Self {
        let mut n = Self {
            sparse: Vec::new(), fifo: [0; 2112], command: 0xFF,
            column: 0, row: 0, fifo_pos: 0, status14: 3, pio_remaining: 0, pio_done: false, irq_pending: false, active: false, irq_delay: 0, irq_servicing: false, nand_cmd: 0, id_idx: 0,
            smd_pages: Vec::new(), smd_spare: Vec::new(), smd_count: 0, efsparti: Vec::new(), cla_ranges: Vec::new(), fs_ranges: Vec::new(),
        };
        let bin = Path::new(dir).join("C3520XFLJ1_BIN");
        // Блок 0: честная таблица разделов EFSPARTI из factory-дампа .smd.
        // Заголовок файла SMDHEAD0 занимает 0x120 байт; дальше идёт страница 0
        // NAND с magic "EFSPARTI" (0x134) и 12 записями разделов по 0x20 байт.
        let smd = Path::new(dir).join("C3520XFLJ1_C352WOXELJ1.smd");
        let mut block0 = {
            let mut b = vec![0xFFu8; 0x20000];
            if let Ok(mut f) = fs::File::open(&smd) {
                use std::io::Read;
                let mut page = [0u8; 0x2000];
                let mut tmp = [0u8; 0x2000 + 0x120];
                if f.read(&mut tmp).unwrap_or(0) > 0x120 {
                    page.copy_from_slice(&tmp[0x120..]);
                    b[..0x2000].copy_from_slice(&page);
                }
            }
            b
        };
        // Реальный дамп NAND: SMDHEAD0 0x800 байт, далее 30208 страниц
        // 2048 байт данных + 64 байта OOB (делимость 0x800/0x840).
        if crate::memory::WORKAROUNDS.load(std::sync::atomic::Ordering::Relaxed) {
            let smd_all = fs::read(&smd).unwrap_or_default();
            // Блок 0 — это реальная страница 0 NAND из дампа (SMDHEAD0 занимает
            // 0x800 байт, а не 0x120). Копирование из файлового заголовка давало
            // мусор вместо заголовка запроса demand-paging по адресу 0x100.
            if smd_all.len() >= 0x2800 {
                block0[..0x2000].copy_from_slice(&smd_all[0x800..0x2800]);
            }
            if smd_all.len() > 0x800 {
                let cnt = (smd_all.len() - 0x800) / 0x840;
                for i in 0..cnt {
                    let off = 0x800 + i * 0x840;
                    let mut d = [0u8; 2048];
                    d.copy_from_slice(&smd_all[off..off + 2048]);
                    let mut o = [0u8; 64];
                    o.copy_from_slice(&smd_all[off + 2048..off + 2112]);
                    n.smd_pages.push(d);
                    n.smd_spare.push(o);
                }
                n.smd_count = cnt;
            }
            // EFSPARTI: magic 0x134, число записей 0x13C, сами записи по 0x20
            // начинаются с 0x144 (имя 8 байт, 8 байт 0xFF, затем start/used/alloc).
            // В .smd разделы уложены вплотную: packed_start = накопленная сумма
            // used-блоков (всего 0x1D8 = 472 блока).
            let mut packed = 0u32;
            for i in 0..12usize {
                let o = 0x144 + i * 0x20;
                if o + 0x1C > smd_all.len() { break; }
                let start = u32::from_le_bytes(smd_all[o + 0x10..o + 0x14].try_into().unwrap());
                let used = u32::from_le_bytes(smd_all[o + 0x14..o + 0x18].try_into().unwrap());
                if used != 0 && used <= 0x1D8 {
                    n.efsparti.push((start, used, packed));
                    packed += used;
                }
            }
        }
        // WORKAROUND: factory BML metadata in NAND blocks 0x3EA..0x3FF is absent from .smd update images
        // Страница BML собирается только из реальных 12 записей EFSPARTI (base 0x144).
        if crate::memory::WORKAROUNDS.load(std::sync::atomic::Ordering::Relaxed) && !n.efsparti.is_empty() {
            let mut page = vec![0xFFu8; 0x800];
            // Нативный формат BML-заголовка (0x68 байт), подтверждён по коду:
            //   читатель 0xC0064C68 копирует с блока ровно 0x68 байт в 0xC9EF5ACC;
            //   валидатор 0xC007A528 проверяет [0]==[0x64]==0x01020304,
            //   count=[8] в 1..=0x16 и Σ(0..0x67) ≡ 0 (mod 256).
            //   писатель 0xC06362F4 кладёт контрольную сумму именно в [4].
            page[0..4].copy_from_slice(&0x0102_0304u32.to_le_bytes());
            page[4..8].copy_from_slice(&0u32.to_le_bytes()); // контрольная сумма (заполняется ниже)
            page[8..12].copy_from_slice(&0x15u32.to_le_bytes()); // count = 21
            // Записи [0xC..0x68): пустой резерв (нет фейковых бэд-блоков),
            // 0 = свободная запись резервуара для 0xC00DE378/0xC00DE438.
            page[0x0C..0x68].fill(0);
            page[0x64..0x68].copy_from_slice(&0x0102_0304u32.to_le_bytes());
            // Карта всех 12 разделов из EFSPARTI: start/used/alloc.
            for (i, &(start, used, packed)) in n.efsparti.iter().enumerate() {
                let o = 0x80 + i*0x10;
                page[o..o+4].copy_from_slice(&start.to_le_bytes());
                page[o+4..o+8].copy_from_slice(&used.to_le_bytes());
                page[o+8..o+12].copy_from_slice(&packed.to_le_bytes());
            }
            // Заголовок demand-paging (0xC0147594): тип (0..2) и счётчик
            // читаются по смещению 0x100 страницы. Реальные значения есть
            // в странице 0 дампа .smd (0x900), а не в подставной карте разделов.
            let smd_hdr = fs::read(&smd).unwrap_or_default();
            if smd_hdr.len() >= 0x940 {
                page[0x100..0x140].copy_from_slice(&smd_hdr[0x900..0x940]);
            }
            // Paging-дескриптор (0x300) — из первой записи EFSPARTI.
            let (start, used, _) = n.efsparti[0];
            for &o in &[0x300usize, 0x304] {
                page[o..o+4].copy_from_slice(&(start.wrapping_shl(17)).to_le_bytes());
            }
            // Реальные paging-дескрипторы NAND (block_addr, size, type, id)
            // находятся в дампе .smd. Прошивка разбирает таблицу 32 x 0x18
            // с конца (0xC0147506: r5 = base + 0x2E8, шаг -0x18) и останавливается
            // на первом пустом (-1) дескрипторе. Сжатая таблица из
            // ER_FLASH_CB_PAGE1.bin содержит не адреса блоков, а смещения
            // распакованных страниц, поэтому 0xC016FF10 её отвергал.
            if let Ok(smd) = fs::read("/home/bogdan/Downloads/C3520XELJ1/C3520XFLJ1_C352WOXELJ1.smd") {
                let ndesc = 7usize;
                if smd.len() >= 0xD58 + ndesc * 0x18 {
                    let dst = 0x300 + (32 - ndesc) * 0x18;
                    for i in 0..ndesc {
                        let src = 0xD58 + ((ndesc + 1 - i) % ndesc) * 0x18;
                        page[dst + i*0x18..dst + (i+1)*0x18]
                            .copy_from_slice(&smd[src..src + 0x18]);
                    }
                }
            }
            page[0x308..0x30C].copy_from_slice(&(n.efsparti.len() as u32).to_le_bytes());
            page[0x30C..0x310].copy_from_slice(&(used.wrapping_shl(17)).to_le_bytes());
            // Контрольная сумма заголовка — в [4] (как пишет 0xC06362F4):
            // обнуляем поле, считаем Σ(0..0x67) и кладём -(Σ)&0xFF.
            page[4..8].copy_from_slice(&0u32.to_le_bytes());
            let sum: u32 = page[..0x68].iter().map(|&x| x as u32).sum();
            page[4] = (0u32).wrapping_sub(sum) as u8;
            for blk in 0x3EAu32..=0x3FFu32 {
                n.add(blk.wrapping_shl(0x11), page.clone());
            }
            // Тот же честный блок данных должен отдаваться при чтении блока 0
            // (src=0, offset 0x300), откуда 0xC01547CC берёт paging-таблицу.
            block0[0x300..0x600].copy_from_slice(&page[0x300..0x600]);
            // Свободный блок 0x3E9 (< резервуара) с теми же реальными дескрипторами.
            n.add(0x3E9u32.wrapping_shl(0x11), page.clone());
        }
        n.add(0x000000, block0);
        n.add(0x020000, load_cla(&bin, "C3520XELaFleur.bmp", 0x20000));
        n.add_cla(0x040000, load_raw(&bin, "C3520XELaFleur.bootlcdact", 0x20000));
        n.add(0x060000, load_cla(&bin, "C3520XELaFleur.cla/ER_FLASH_CB_ROOT", 0x20000));
        n.add(0x080000, load_cla(&bin, "C3520XELaFleur.cla/ER_FLASH_CB_MAIN", 0xC00000));
        n.add(0xC80000, load_cla(&bin, "C3520XELaFleur.cla/ER_FLASH_NCB_DSP", 0x60000));
        n.add(0xCE0000, load_cla(&bin, "C3520XELaFleur.cla/ER_FLASH_CB_PAGE1", 0x600000));
        n.add(0x12E0000, load_cla(&bin, "C3520XELaFleur.cla/ER_RAM_CB", 0x40000));
        // FAT-тома a/b/c/d (#08–#11 в .ptt) кладём по их логическим смещениям
        // (block*0x20000), чтобы при чтении логических блоков a=153..d=880
        // прошивка получала реальные FAT-разделы, а не 0xFF.
        for (off, name) in [
            (0x0132_0000u32, "C3520XF_Open_Europe_Common_FS_1.image"),
            (0x03F6_0000,   "C3520XF_Open_Europe_Common_FS_2.image"),
            (0x0546_0000,   "C3520XF_Open_Europe_Common_FS_3.image"),
            (0x06E0_0000,   "C3520XF_Open_Europe_Common_FS_4.image"),
        ] {
            if let Ok(data) = fs::read(bin.join(name)) {
                if !data.is_empty() { n.fs_ranges.push((off, data)); }
            }
        }
        n
    }

    fn add(&mut self, off: u32, data: Vec<u8>) { self.sparse.push((off, data)); }

    fn add_cla(&mut self, off: u32, data: Vec<u8>) {
        self.cla_ranges.push((off, data.len() as u32));
        self.sparse.push((off, data));
    }

    pub fn load_decompressed(&mut self, off: u32, data: Vec<u8>) {
        self.sparse.retain(|(o, _)| *o != off);
        if !data.is_empty() { self.sparse.push((off, data)); }
    }

    /// Модель factory-форматированного BML: базовый маппинг logical→physical.
    /// На реальном устройстве эта таблица создаётся при форматировании NAND
    /// (factory) и отсутствует в update-образе .smd; в application-прошивке её
    /// инициализатора нет (проверено дизасмом всех писателей 0xC9EF5B34 и
    /// полным 200M-трейсом). Здесь она строится из реальной таблицы разделов
    /// EFSPARTI (.smd): каждый блок раздела отображается в себя (identity),
    /// а логический блок 0 — на служебный блок с заголовком/дескрипторами.
    pub fn factory_map(&self) -> Vec<(u32, u32)> {
        let mut v = Vec::new();
        v.push((0u32, 0x3E9u32));
        for &(start, used, _packed) in &self.efsparti {
            for b in 0..used {
                v.push((start.wrapping_add(b), start.wrapping_add(b)));
            }
        }
        v
    }

    /// Транслирует физический адрес NAND в номер упакованной страницы .smd.
    fn smd_page(&self, addr: u32) -> Option<usize> {
        if self.smd_count == 0 || self.efsparti.is_empty() { return None; }
        let block = addr / 0x2_0000;
        let in_block = (addr % 0x2_0000) / 0x800;
        for &(start, count, packed) in &self.efsparti {
            if block >= start && block < start.wrapping_add(count) {
                let p = packed.wrapping_add(block - start).wrapping_mul(64).wrapping_add(in_block);
                if (p as usize) < self.smd_count { return Some(p as usize); }
                return None;
            }
        }
        None
    }

    pub fn read_image(&self, addr: u32) -> u8 {
        // Пользовательские FAT-тома FS_* (.ptt): отдаём напрямую из образа.
        for &(o, ref d) in &self.fs_ranges {
            if addr >= o && addr < o.wrapping_add(d.len() as u32) {
                return d[(addr - o) as usize];
            }
        }
        // Сырые страницы NAND из дампа .smd имеют приоритет над
        // распакованными .cla: demand-paging разбирает заголовки страниц.
        if crate::memory::WORKAROUNDS.load(std::sync::atomic::Ordering::Relaxed) {
            if let Some(p) = self.smd_page(addr) {
                return self.smd_pages[p][(addr % 0x800) as usize];
            }
        }
        // Разделы с готовым упакованным образом .cla имеют приоритет
        // над сжатыми страницами .smd.
        for &(o, len) in &self.cla_ranges {
            if addr >= o && addr < o.wrapping_add(len) {
                let i = (addr - o) as usize;
                if let Some(&(_, ref b)) = self.sparse.iter().find(|&&(o2, _)| o2 == o) {
                    if i < b.len() { return b[i]; }
                }
            }
        }
        if let Some(p) = self.smd_page(addr) {
            return self.smd_pages[p][(addr % 0x800) as usize];
        }
        for (o, b) in &self.sparse {
            if addr >= *o {
                let i = (addr - *o) as usize;
                if i < b.len() { return b[i]; }
            }
        }
        0xFF
    }

    /// Hamming ECC 512-байтного сектора (24 бита чётности по позициям битов).
    /// При равенстве кодов синдром 0xC0A8A870 равен нулю.
    fn sector_ecc(data: &[u8]) -> [u8; 3] {
        let mut parity = [0u8; 24];
        for (i, &b) in data.iter().enumerate() {
            for bit in 0..8u32 {
                if (b >> bit) & 1 != 0 {
                    let pos = (i as u32) * 8 + bit;
                    for k in 0..24u32 { if (pos >> k) & 1 != 0 { parity[k as usize] ^= 1; } }
                }
            }
        }
        let mut out = [0u8; 3];
        for k in 0..24usize { if parity[k] != 0 { out[k / 8] |= 1 << (k % 8); } }
        out
    }

    /// Spare/OOB страницы: 3 байта ECC на каждый из 4 секторов по 512 байт
    /// со смещениями 1, 0x11, 0x21, 0x31 (как читает 0xC0A8A870).
    pub fn spare_for_page(&self, page_addr: u32) -> [u8; 0x40] {
        if self.fs_ranges.iter().any(|&(o, ref d)| page_addr >= o && page_addr < o.wrapping_add(d.len() as u32)) {
            let mut out = [0xFFu8; 0x40];
            for sec in 0..4u32 {
                let mut buf = [0u8; 512];
                for i in 0..512usize { buf[i] = self.read_image(page_addr.wrapping_add(sec * 512 + i as u32)); }
                let e = Self::sector_ecc(&buf);
                let o = 1usize + sec as usize * 0x10;
                out[o..o + 3].copy_from_slice(&e);
            }
            return out;
        }
        if self.cla_ranges.iter().any(|&(o, len)| page_addr >= o && page_addr < o.wrapping_add(len)) {
            let mut out = [0xFFu8; 0x40];
            for sec in 0..4u32 {
                let mut buf = [0u8; 512];
                for i in 0..512usize { buf[i] = self.read_image(page_addr.wrapping_add(sec * 512 + i as u32)); }
                let e = Self::sector_ecc(&buf);
                let o = 1usize + sec as usize * 0x10;
                out[o..o + 3].copy_from_slice(&e);
            }
            return out;
        }
        if let Some(p) = self.smd_page(page_addr) {
            return self.smd_spare[p];
        }
        let mut out = [0xFFu8; 0x40];
        for sec in 0..4u32 {
            let mut buf = [0u8; 512];
            for i in 0..512usize { buf[i] = self.read_image(page_addr.wrapping_add(sec * 512 + i as u32)); }
            let e = Self::sector_ecc(&buf);
            let o = 1usize + sec as usize * 0x10;
            out[o..o + 3].copy_from_slice(&e);
        }
        out
    }

    fn latch(&mut self) {
        let start = self.row.wrapping_mul(2048).wrapping_add(self.column);
        for i in 0..2048 { self.fifo[i] = self.read_image(start.wrapping_add(i as u32)); }
        self.fifo_pos = 0;
    }

    pub fn start_pio(&mut self, n: usize) { self.pio_remaining = n; self.fifo_pos = 0; self.pio_done = false; }

    /// Прозрачный перехват записи в 0x74002020 (данные/команды NAND).
    pub fn on_data_write(&mut self, v: u8) {
        if v == 0xFF || v == 0x90 || v == 0x70 || v == 0x30 {
            self.active = true;
            eprintln!("[NANDCMD] cmd={:02x} pio_rem={}", v, self.pio_remaining);
        }
        if v == 0xFF {  // RESET
            self.pio_remaining = 0; self.pio_done = true;
            self.irq_delay = 120;  // IRQ позже: драйвер успеет инициализировать колбек
        } else if v == 0x90 {  // READ ID
            let id = [0xECu8,0xF1,0x00,0x95,0x40,0x00];
            for (i,&b) in id.iter().enumerate() { self.fifo[i] = b; }
            self.fifo_pos = 0; self.pio_remaining = 6; self.pio_done = false;
            self.irq_delay = 120; self.irq_pending = true;
        } else if v == 0x70 {  // READ STATUS
            self.fifo[0] = 0xE0; self.fifo_pos = 0;
            self.pio_remaining = 1; self.pio_done = false;
        } else if v == 0x30 {  // READ START
            let page = self.row.wrapping_mul(2048).wrapping_add(self.column);
            for i in 0..2048usize { self.fifo[i] = self.read_image(page.wrapping_add(i as u32)); }
            for i in 0..64usize { self.fifo[2048+i] = 0xFF; }
            self.fifo_pos = 0; self.pio_remaining = 2112; self.pio_done = false;
            self.irq_delay = 120; self.irq_pending = true;
        } else {
            self.nand_cmd = v;
            if v != 0x00 && v != 0x04 { self.irq_delay = 120; self.irq_pending = true; }
        }
    }

    pub fn on_status_write(&mut self, _v: u32) { self.irq_pending = false; self.irq_servicing = false; }

    pub fn read(&mut self, addr: u32) -> u32 {
        let off = addr.wrapping_sub(BASE);
        if off > 0xFFFF { return 0; }
        match off {
            0x014 => self.status14,
            0x2C if self.pio_remaining > 0 || self.pio_done => {
                if self.pio_done {
                    0x8000_0600u32   // бит 9 (done) + бит 10 (FIFO пуст)
                } else {
                    let width = self.pio_remaining.min(4) - 1;
                    0x8000_0000u32 | ((width as u32) << 20)  // бит 10 снят
                }
            }
            0x0C0 => 0x16C9,
            0x408 => 0xFFFF_FFFF,
            0x100 => 0,
            // PIO-чтение NAND: 0x74002020 выдаёт байты защёлкнутой страницы.
            0x20 => {
                let v = self.fifo[self.fifo_pos % 2112] as u32;
                self.fifo_pos += 1;
                if self.pio_remaining > 0 {
                    self.pio_remaining -= 1;
                    if self.pio_remaining == 0 { self.pio_done = true; self.irq_delay = 120; }
                }
                v
            }
            _ => {
                if off >= 0x800 && off < 0x800 + 2048 {
                    let v = self.fifo[self.fifo_pos % 2112] as u32;
                    self.fifo_pos += 1;
                    v
                } else { 0 }
            }
        }
    }

    pub fn write(&mut self, addr: u32, value: u32) {
        let off = addr.wrapping_sub(BASE);
        if off > 0xFFFF { return; }
        match off {
            0x2C if crate::memory::WORKAROUNDS.load(std::sync::atomic::Ordering::Relaxed) => {
                self.irq_pending = false;  // W1C: сброс активного IRQ
                self.irq_servicing = false;
            }
            0x20 if crate::memory::WORKAROUNDS.load(std::sync::atomic::Ordering::Relaxed) => {
                let v = value & 0xFF;
                if v == 0xFF {   // RESET
                    self.pio_remaining = 0; self.pio_done = true;
                    self.irq_pending = true;
                } else if v == 0x90 {  // READ ID
                    self.nand_cmd = 0x90;
                    let id = [0xECu8,0xF1,0x00,0x95,0x40,0x00,0x00,0x00];
                    for (i,&b) in id.iter().enumerate() { self.fifo[i] = b; }
                    self.fifo_pos = 0; self.pio_remaining = 6; self.pio_done = false;
                    self.irq_delay = 120; self.irq_pending = true;
                } else if self.nand_cmd == 0x90 {
                    self.id_idx += 1;
                }
            }
            0x000 => self.command = value & 0xFF,
            0x004 => { self.column = value & 0xFFF; self.fifo_pos = 0; }
            0x008 => self.row = value & 0xFFFF,
            0x00C => self.row |= (value & 0xFF) << 16,
            0x010 => self.status14 = value & 3,
            _ => {}
        }
        let v = value & 0xFF;
        if v == 0x30 && self.command == 0x00 { self.latch(); }
        if v == 0x00 { self.command = 0x00; self.fifo_pos = 0; }
        if v == 0x90 { self.command = 0x90; }
        if v == 0x70 { self.command = 0x70; }
    }
}

fn fill(n: usize, v: u8) -> Vec<u8> { vec![v; n] }

fn load_raw(dir: &Path, name: &str, cap: usize) -> Vec<u8> {
    let mut b = fill(cap, 0xFF);
    if let Ok(raw) = fs::read(dir.join(name)) {
        let n = raw.len().min(cap);
        b[..n].copy_from_slice(&raw[..n]);
    }
    b
}

fn load_cla(dir: &Path, name: &str, cap: usize) -> Vec<u8> {
    let mut b = fill(cap, 0xFF);
    if let Ok(raw) = fs::read(dir.join(name)) {
        let off = if raw.len() > 0x2000 { 0x2000 } else { 0 };
        let n = (raw.len() - off).min(cap);
        b[..n].copy_from_slice(&raw[off..off + n]);
    }
    b
}
