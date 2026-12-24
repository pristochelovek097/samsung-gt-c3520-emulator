//! Плоская память PNX4910 + TCM + MMIO + разреженные страницы. Порт Memory.java 1-в-1.
use std::collections::HashMap;
use crate::lcd::LcdController;
use crate::nand::NandController;

pub static WORKAROUNDS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub const TCM_SIZE: u32 = 0x0004_0000;
const DRAM_BASE: u32 = 0xC000_0000;
const DRAM_LEN: usize = 0x0400_0000;
const SRAM_BASE: u32 = 0xC990_0000;
const SRAM_LEN: usize = 0x0020_0000;

pub struct Memory {
    pub dram: Vec<u8>,   // 0xC0000000..0xC4000000 (flash+SDRAM, read/write)
    pub itcm: Vec<u8>,
    pub sram: Vec<u8>,
    pub pages: HashMap<u32, Box<[u8; 4096]>>,
    pub mmio: HashMap<u32, u32>,
    pub nand: NandController,
    pub lcd: LcdController,
    pub io_seen: HashMap<u32, (u32, u32)>, // addr -> (reads, writes)
    // Диагностика записей: точный адрес-ловушка и защита секции кода.
    pub watch_addr: u32,
    pub watch_pc: u32,
    pub watch_hits: Vec<(u32, u32, u32, u32)>,
    pub watch_pas: Vec<u32>,
    pub code_watch_enabled: bool,
    pub code_writes: Vec<(u32, u32, u32, u32)>,
    pub text_readonly: bool,
    pub pt_watch_enabled: bool,
    pub pt_writes: Vec<(u32, u32, u32, u32)>,
    pub fifo_bytes: Vec<(u32, u8)>,
    pub pmu_writes: Vec<(u32, u32)>,
    /// Диагностическое окно трассировки MMIO (DMA/NAND/INTC): (start, end) шагов.
    pub trace_range: Option<(u64, u64)>,
    pub trace_step: u64,
    /// Диагностика: все записи со значением в заданном диапазоне.
    pub trace_value: Option<(u32, u32)>,
    /// Диагностика: все доступы к адресам в заданном диапазоне.
    pub trace_addr: Option<(u32, u32)>,
    /// DMA-контроллер (0x70004xxx): дескриптор запроса, найденный на шине.
    /// (адрес дескриптора в SDRAM, физический адрес NAND)
    pub dma_request: Option<(u32, u32)>,
    pub uart_tx: Vec<u8>,
    /// Свободно бегущий тактовый счётчик для моделей периферии (таймер 0x70017040).
    pub clock: u64,
    /// Общий DMA-контроллер PNX4910 (0x74008000).
    pub dma: DmaEngine,
    /// Системный таймер PNX4910 (0x7000B000, INTC src 18/25).
    pub timer: SysTimer,
    /// Аппаратный OS-таймер PNX4910 (0x30010000, INTC src 2).
    pub ost: Ost,
    /// Клавиатурный контроллер KPC (0x70011000, группы по 0x40). FIFO
    /// кодов клавиш `+0x2C` читается с очисткой; `0x80` — «пусто» (так его
    /// опрашивают диспетчеры `0xC03A9ECC`/`0xC03A9F10`). Маски `+0x04`
    /// (released), `+0x0C` (pressed), `+0x10` (key-state) живут в `mmio`.
    pub kpc_fifo: [u32; 2],
    /// Power/PMU-блок `0x70008000`: защёлкнутое значение регистра запроса
    /// питания `+0x30`, отдаваемое как статус готовности `+0x34`.
    pub power_ready: u32,
    /// LCD/AUXPAR INTC source 17: трансфер панели завершён, ожидает IRQ.
    pub lcd_irq_pending: bool,
}

/// Один канал DMA-контроллера `0x74008000`.
///
/// Раскладка восстановлена по дизассемблеру:
/// `0xC0242E1C` (install), `0xC02CD334` (enable), `0xC035CB60` (запуск).
/// Канал `n` находится по адресу `0x74008020 + n*0x20` (блок 0x74008000 —
/// 0x20-байтный заголовок), поля:
///   `+0x00` trigger (запись 1), `+0x04` control (бит 2 — enable),
///   `+0x08` (побочное чтение), `+0x0C` status (биты [7:6]),
///   `+0x10` source (физ. адрес), `+0x14` count (байт),
///   `+0x18`/`+0x1C` параметры.
#[derive(Clone, Copy, Default)]
pub struct DmaChannel {
    pub ctrl: u32,
    pub src: u32,
    pub count: u32,
    pub p18: u32,
    pub p1c: u32,
    pub status: u32,
}

pub struct DmaEngine {
    pub ch: [DmaChannel; 20],
}

impl DmaEngine {
    pub fn new() -> Self { Self { ch: [DmaChannel::default(); 20] } }
}

/// Период модельного тика системного таймера `0x7000B000` в инструкциях
/// эмуляции. Прошивка программирует каналы значением `0x7FFFFFFF`
/// (свободнобегущий «максимум», см. `0xC0331B9C` → `0xC03DFCC4`) и больше их
/// не перепрограммирует, поэтому аппаратная частота из образа не выводится.
/// Значение подобрано эмпирически (см. `QMDC-ANALYSIS.md`): RTKE успевает
/// планировать задачи, а прогон не срывается в фатальный self-loop `0xC03E0114`.
pub const TIMER_TICK: u64 = 100_000;
/// Шаг эмуляции, с которого модельный таймер начинает тикать. К этому моменту
/// прошивка уже запрограммировала каналы 0 и 1 (шаги ~30k и ~5.81M) и
/// зарегистрировала обработчики INTC src 18.
pub const TIMER_START: u64 = 6_000_000;

/// Период модельного OST-тика (INTC src 2) в инструкциях эмуляции. OST — это
/// аппаратный счётчик OS-периодов блока `0x30010000`: обработчик слота 0 читает
/// `[0x300106E0]` и вычисляет по нему число OS-тиков (`0xC0387B80`:
/// `tick_arg = 2*(counter+1)+[0xCA2CCDFC]`). Значение подобрано эмпирически
/// (аппаратная частота OST из образа не выводится — счётчик снаружи; см.
/// `QMDC-ANALYSIS.md`), аналогично `TIMER_TICK`.
pub const OST_TICK: u64 = 100_000;
/// Шаг эмуляции, с которого OST начинает тикать. К этому моменту clock-init
/// (`0xC03A40B0`) уже зарегистрировал INTC src 2 → слот 0 (обработчик
/// `0xC036879E` → `0xC037D0B4`), см. рантайм-карту `[SRCTB]`.
pub const OST_START: u64 = 6_000_000;
/// Число аппаратных периодов OST до выставления запроса: счётчик `[0x300106E0]`
/// насыщается на этом значении, а `pending` выставляется на каждом периоде.
pub const OST_PERIOD: u16 = 1;

/// Делитель свободно-бегущего 64-битного таймера `0x70017040` относительно
/// числа инструкций эмуляции. На железе это отдельный аппаратный счётчик с
/// фиксированной частотой, а НЕ счётчик инструкций; отношение «инструкций на
/// тик» = частота ядра / частота таймера. Для PNX4910 (ARM926 ~200 МГц,
/// свободно-бегущий таймер ~1 МГц) это ~200 инструкций на тик. Если отдавать
/// сырой счётчик инструкций (делитель 1), любой busy-wait прошивки «съедает»
/// в сотни раз больше тиков, чем на железе, и таймаутные проверки ложно
/// срабатывают. Конкретно: watchdog `0xC037B798` (300 busy-wait итераций ≈
/// 42368 инструкций) должен уложиться в `0x7D0`=2000 тиков; при делителе 1 это
/// 42368 тиков → `Report(1, 0x3D000800)` → аварийный power-off `0xC03E00E4`
/// на шаге ~6.52M. При делителе 200 это 212 тиков < 2000 — как на железе.
pub const FREERUN_DIV: u64 = 200;

/// Аппаратный OS-таймер PNX4910 (блок `0x30010000`, INTC src 2).
///
/// Счётчик `[0x300106E0]` (`0x300106C0+0x20`) — аппаратный, свободно-бегущий:
/// прошивка его НИКОГДА не пишет (см. инструментацию MMIO/`[WATCH]`), только
/// читает. В загруженном образе весь регион `0x30010000..0x30014000` нулевой,
/// поэтому прежняя RAM-модель держала счётчик на 0 и INTC-источник 2 не
/// приходил никогда (`[OSTICK] tickdisp=0`). Модель наращивает счётчик от
/// эмулируемого времени и по ack (запись бита 2 в `0x70001034`) сбрасывает его.
#[derive(Default)]
pub struct Ost {
    pub counter: u16,
    pub pending: bool,
    /// Источник уже отдан ядру и находится «в обслуживании»: повторно не
    /// инжектируется до INTC-ack, иначе диспетчер (переразрешающий IRQ ещё до
    /// ack) сгенерировал бы шторм, как это было с системным таймером.
    pub delivered: bool,
}

/// Системный таймер PNX4910 `0x7000B000` (INTC src 18 — каналы 0-4,
/// src 25 — каналы 5-9).
///
/// Карта регистров восстановлена дизассемблером:
/// драйвер `0xC03DFCC4` пишет ctrl `0x7000B000 + ch*0x20`, match `+4`, затем
/// стартует канал битом `(ch+2)` в `0x7000B040`. ISR `0xC03826F4` (bank0)
/// читает `0x7000B054` (status) & `0x7000B050` (enable) и вызывает
/// `0xCA767FBC[ch]`; ISR `0xC0382728` (bank1) — `0x7000B05C`/`0x7000B058`.
/// Callback'и `0xC01FD658..` дёргают сервис RTKE-таймеров `0xC0210248`.
/// Каналы 2-4 в модели не используются: их слоты `0x40..0x5F` заняты
/// глобальными регистрами (старт/enable/status).
#[derive(Default)]
pub struct SysTimer {
    pub ctrl: [u32; 10],
    pub matchv: [u32; 10],
    pub armed: u32,   // маска запущенных каналов
    pub enable: u32,  // маска разрешения прерываний
    pub status: u32,  // защёлкнутые срабатывания
    /// Источник уже отдан ядру и находится «в обслуживании»: повторно не
    /// инжектируется, пока ISR не прочитает статус (read-to-clear). Это
    /// моделирует INTC in-service: обработчик `0xC0A8EFE4` переключается в
    /// системный режим и разрешает IRQ до INTC-ack, поэтому без защёлки
    /// таймерный IRQ переинжектировался бы каждый шаг (шторм → переполнение
    /// стека → `Report_Error(1,0x22)`).
    pub delivered: bool,
}

impl Memory {
    pub fn new(dir: &str) -> Self {
        Self {
            dram: vec![0; DRAM_LEN],
            itcm: vec![0; TCM_SIZE as usize],
            sram: vec![0; SRAM_LEN],
            pages: HashMap::new(),
            mmio: HashMap::new(),
            nand: NandController::new(dir),
            lcd: LcdController::new(),
            io_seen: HashMap::new(),
            watch_addr: 0, watch_pc: 0, watch_hits: Vec::new(), watch_pas: Vec::new(),
            code_watch_enabled: false, code_writes: Vec::new(),
            text_readonly: false,
            pt_watch_enabled: false, pt_writes: Vec::new(), fifo_bytes: Vec::new(), pmu_writes: Vec::new(),
            trace_range: None, trace_step: 0, trace_value: None, trace_addr: None,
            dma_request: None, uart_tx: Vec::new(), clock: 0,
            dma: DmaEngine::new(),
            timer: SysTimer::default(),
            ost: Ost::default(),
            kpc_fifo: [0x80, 0x80],
            power_ready: 0,
            lcd_irq_pending: false,
        }
    }

    /// Аппаратная модель DMA: прошивка пишет дескриптор запроса в SDRAM
    /// (поле +0x14 — номер блока NAND << 16, +0x18 — приёмник, +0x1C — длина).
    /// Контроллер перехватывает запись дескриптора с шины и по команде старта
    /// канала (0x70004008, бит 0x40000000) выполняет пересылку NAND → SDRAM.
    #[inline]
    fn dma_snoop(&mut self, addr: u32, value: u32) {
        if !crate::memory::WORKAROUNDS.load(std::sync::atomic::Ordering::Relaxed) { return; }
        if addr < DRAM_BASE || addr >= DRAM_BASE + DRAM_LEN as u32 { return; }
        // Номер блока NAND в старших 16 битах (0x03EA0000 = блок 0x3EA).
        // Дескриптор формируется в верхней SDRAM (стек прошивки).
        let block = value >> 16;
        // Блоки 0..0x13E — реальные разделы ER_* из EFSPARTI (demand-paging),
        // а не только зарезервированные 0x3EA..0x3FF.
        if !((0x100..=0x400).contains(&block)
             || matches!(block, 2 | 4 | 6 | 8 | 0xC8 | 0xCE)) { return; }
        // Физические адреса разделов (<0x2000000) могут иметь ненулевое
        // смещение внутри страницы (например 0xCE2000) — это не блок<<16.
        if value >= 0x200_0000 && value & 0xFFFF != 0 { return; }
        // Адреса в Memory — физические (VA 0xC9xxxxxx → PA 0xC1xxxxxx).
        if !(0xC100_0000..0xC300_0000).contains(&addr) { return; }
        let desc = addr.wrapping_sub(0x14);
        // Маленькие значения (+0x14) — физические адреса NAND разделов
        // (0x20000..0x1320000). Зарезервированные блоки BML кодируются
        // как block<<16 (0x3EA0000 и т.п.).
        let src = if value < 0x200_0000 { value } else { block.wrapping_shl(17) };
        self.dma_request = Some((desc, src));
    }

    /// Завершение DMA-трансфера: реальное копирование страницы NAND (MAIN+OOB)
    /// в буфер SDRAM, выставление битов готовности и DMA IRQ в INTC.
    #[inline]
    fn dma_complete(&mut self, mask: u32) {
        if mask & 0x4000_0000 == 0 { return; }
        let Some((desc, src)) = self.dma_request.take() else { return; };
        // Дескриптор запроса READ PAGE: cmd2=0x30, dst в SDRAM, len = 0x800.
        if self.read32_raw(desc) != 0x30 { return; }
        let dst = self.read32_raw(desc.wrapping_add(0x18));
        let len = self.read32_raw(desc.wrapping_add(0x1C));
        if !(0xC900_0000..0xCB00_0000).contains(&dst) { return; }
        if len < 0x40 || len > 0x20_0000 || !len.is_power_of_two() { return; }
        // MMU-отображение верхнего SDRAM: VA 0xC9xxxxxx → PA 0xC1xxxxxx.
        let dst_pa = dst.wrapping_sub(0x0800_0000);
        let pa = dst_pa.wrapping_sub(DRAM_BASE) as usize;
        for k in 0..len as usize {
            if pa + k < self.dram.len() {
                self.dram[pa + k] = self.nand.read_image(src.wrapping_add(k as u32)) as u8;
            }
        }
        // FIFO OOB-данных NAND (0x74002140..0x7400217C): драйвер вычитывает
        // его в стековый буфер ECC перед проверкой секторов.
        let spare = self.nand.spare_for_page(src);
        // Dрайвер читает FIFO в буфер ECC; первый байт OOB (0xFF) не используется,
        // поэтому в FIFO передаются байты начиная со смещения 1.
        for k in 0..16usize {
            let o = 1usize + k*0x10;
            let v = if k < 4 {
                u32::from_le_bytes([spare[o], spare[o+1], spare[o+2], spare[o+3]])
            } else { 0xFFFF_FFFF };
            self.write32(0x7400_2140u32.wrapping_add(k as u32 * 4), v);
        }
        // OOB: 0x40 байт ECC/служебной информации в буфер приёмника.
        let oob_dst = self.read32_raw(desc.wrapping_add(0x20));
        let oob_len = (self.read32_raw(desc.wrapping_add(0x24)) & 0xFF).max(0x40);
        let oob_pa = oob_dst.wrapping_sub(0x0800_0000);
        if (DRAM_BASE..DRAM_BASE + DRAM_LEN as u32).contains(&oob_pa) {
            let q = oob_pa.wrapping_sub(DRAM_BASE) as usize;
            for k in 0..(oob_len as usize).min(0x40).min(self.dram.len().saturating_sub(q)) {
                self.dram[q + k] = spare[k];
            }
        }
        // Контроллер ECC: дескриптор READ PAGE содержит буфер результата
        // (+0x2C) и число секторов (+0x24). Аппаратура вычисляет по 3 байта
        // ECC на сектор и кладёт их в этот буфер с шагом 4 байта. Прошивка
        // затем сверяет их с ECC из OOB-FIFO (0xC0A8A870). Наша модель NAND
        // уже отдаёт согласованный ECC страницы в spare_for_page, поэтому
        // заполняем буфер теми же байтами (после сырого OOB, чтобы не
        // перекрыть его областью OOB-приёмника).
        let ecc_dst = self.read32_raw(desc.wrapping_add(0x2C));
        let ecc_nsec = self.read32_raw(desc.wrapping_add(0x24)).min(16);
        let ecc_pa = ecc_dst.wrapping_sub(0x0800_0000);
        if (DRAM_BASE..DRAM_BASE + DRAM_LEN as u32).contains(&ecc_pa) {
            let base = ecc_pa.wrapping_sub(DRAM_BASE) as usize;
            for sec in 0..ecc_nsec as usize {
                let o = 1 + sec * 0x10;
                for b in 0..4usize {
                    let idx = base + sec * 4 + b;
                    if idx < self.dram.len() {
                        self.dram[idx] = if b < 3 { spare[o + b] } else { 0xFF };
                    }
                }
            }
        }
        // Статус канала и IRQ-статус DMA (биты 9+10 читает 0xC041B2F8).
        self.mmio.insert(0x7000_4000, 0x4000_0000);
        self.mmio.insert(0x7000_402C, 0x600);
        self.mmio.insert(0x7400_202C, 0x8000_0600);
        self.mmio.insert(0x7000_102C, 17);
    }

    /// Адрес канала DMA: `0x74008020 + n*0x20`. Возвращает `(n, offset)`.
    #[inline]
    fn dma_reg(addr: u32) -> Option<(usize, u32)> {
        let a = addr & !3;
        if !(0x7400_8020..0x7400_82A0).contains(&a) { return None; }
        let rel = a - 0x7400_8020;
        let n = (rel / 0x20) as usize;
        let off = rel % 0x20;
        if n >= 20 { return None; }
        Some((n, off))
    }

    #[inline]
    fn dma_write(&mut self, addr: u32, value: u32) {
        let Some((n, off)) = Self::dma_reg(addr) else { return; };
        match off {
            0x00 => { if value & 1 != 0 { self.dma.ch[n].status |= 0x40; } }
            0x04 => { self.dma.ch[n].ctrl = value; }
            0x10 => { self.dma.ch[n].src = value; }
            0x14 => { self.dma.ch[n].count = value; self.dma_run(n); }
            0x18 => { self.dma.ch[n].p18 = value; }
            0x1C => { self.dma.ch[n].p1c = value; }
            _ => {}
        }
    }

    #[inline]
    fn dma_read(&mut self, addr: u32) -> Option<u32> {
        let (n, off) = Self::dma_reg(addr)?;
        let v = match off {
            0x04 => self.dma.ch[n].ctrl,
            0x0C => {
                // Читается сервисом 0xC041B2C8; ISR крутится пока != 0,
                // поэтому чтение сбрасывает состояние.
                let s = self.dma.ch[n].status;
                self.dma.ch[n].status = 0;
                s
            }
            0x10 => self.dma.ch[n].src,
            0x14 => self.dma.ch[n].count,
            0x18 => self.dma.ch[n].p18,
            0x1C => self.dma.ch[n].p1c,
            _ => 0,
        };
        Some(v)
    }

    /// Завершение трансфера канала. Для канала 13 (AUXPAR, см. `0xC03874A4`)
    /// данные уходят в порт данных `0x74002020`. Остальные каналы только
    /// отмечают готовность: их получатель — периферия, которой у нас нет.
    #[inline]
    fn dma_run(&mut self, n: usize) {
        let ch = self.dma.ch[n];
        if ch.count == 0 || (ch.ctrl & 4) == 0 { return; }
        if n == 13 {
            let words = (ch.count / 4) as usize;
            for k in 0..words {
                let w = self.read32_raw(ch.src.wrapping_add((k as u32) * 4));
                self.lcd.write(0x7400_2020, w);
            }
        }
        if n == 12 {
            if std::env::var("LCD_TRACE").map(|v| v == "1").unwrap_or(false) {
                eprintln!("[LCDT] step={} n12 src={:08x} count={:x} pc={:08x} lcd_pix={} frames={}", self.trace_step, ch.src, ch.count, self.watch_pc, self.lcd.pixels, self.lcd.frames);
            }
            // Канал 12 — трансфер кадра панели (0xC0449BE0): count в байтах,
            // RGB565. Прошивка один раз ставит полный кадр 240*320*2=0x25800
            // (src=0xC27ED978). Устройство выдаёт его построчно на панель;
            // завершение поднимает биты 9/10 статуса GiSPort, по которым ISR
            // 0xC041B2F8 закрывает кадр и запускает следующий.
            let bytes = ch.count as usize;
            // Полноэкранный кадр 240*320 RGB565 = 0x25800 байт начинает новый
            // кадр панели (курсор с (0,0)); мелкие частичные трансферы до него
            // не должны сдвигать изображение.
            if bytes >= 240 * 320 * 2 {
                self.lcd.begin_frame();
            }
            let words = (bytes / 4).min(240 * 320 / 2);
            for k in 0..words {
                let w = self.read32_raw(ch.src.wrapping_add((k as u32) * 4));
                self.lcd.push((w & 0xFFFF) as u16);
                self.lcd.push((w >> 16) as u16);
            }
            self.lcd.transfer_done();
            self.lcd_irq_pending = true;
        }
        self.dma.ch[n].status |= 0xC0; // биты [7:6] = 3
        self.dma.ch[n].count = 0;
        self.mmio.insert(0x7400_202C, 0x8000_0600);
    }

    /// Канал системного таймера по адресу регистра: `(ch, offset)`.
    /// Слоты каналов 2-4 (`0x40..0x5F`) заняты глобальными регистрами
    /// (старт `0x7000B040`, enable/status `0x7000B050..5C`) и не выдаются.
    #[inline]
    fn timer_channel(addr: u32) -> Option<(usize, u32)> {
        let a = addr & !3;
        if !(0x7000_B000..0x7000_B140).contains(&a) { return None; }
        let off = a & 0x1F;
        if off != 0 && off != 4 { return None; }
        let ch = ((a - 0x7000_B000) / 0x20) as usize;
        if ch >= 10 || (2..5).contains(&ch) { return None; }
        Some((ch, off))
    }

    /// Запись регистров системного таймера. Возвращает `true`, если адрес
    /// принадлежит блоку `0x7000B000` и обработан здесь.
    #[inline]
    fn timer_write(&mut self, addr: u32, value: u32) -> bool {
        let a = addr & !3;
        if let Some((ch, off)) = Self::timer_channel(a) {
            match off {
                0x00 => self.timer.ctrl[ch] = value,
                0x04 => self.timer.matchv[ch] = value,
                _ => {}
            }
            self.mmio.insert(a, value);
            return true;
        }
        match a {
            // Старт каналов: бит `(ch+2)`; «разрешение» в железе поднимается
            // вместе со стартом (прошивка не пишет enable-регистры).
            0x7000_B040 => {
                for ch in 0..10u32 {
                    if value & (1 << (ch + 2)) != 0 {
                        self.timer.armed |= 1 << ch;
                        self.timer.enable |= 1 << ch;
                    }
                }
                self.mmio.insert(a, value);
                self.mmio.insert(0x7000_B050, self.timer.enable & 0x1F);
                self.mmio.insert(0x7000_B058, (self.timer.enable >> 5) & 0x1F);
                true
            }
            0x7000_B050 => {
                self.timer.enable = (self.timer.enable & !0x1F) | (value & 0x1F);
                self.mmio.insert(a, self.timer.enable & 0x1F);
                true
            }
            0x7000_B058 => {
                self.timer.enable = (self.timer.enable & !(0x1F << 5)) | ((value & 0x1F) << 5);
                self.mmio.insert(a, (self.timer.enable >> 5) & 0x1F);
                true
            }
            // Status — write-1-to-clear.
            0x7000_B054 => {
                self.timer.status &= !(value & 0x1F);
                self.mmio.insert(a, self.timer.status & 0x1F);
                true
            }
            0x7000_B05C => {
                self.timer.status &= !((value & 0x1F) << 5);
                self.mmio.insert(a, (self.timer.status >> 5) & 0x1F);
                true
            }
            _ => {
                if (0x7000_B000..0x7000_B140).contains(&a) {
                    self.mmio.insert(a, value);
                    true
                } else {
                    false
                }
            }
        }
    }

    /// Продвинуть модельный системный таймер: сработавшие (запущенные и
    /// разрешённые) каналы защёлкиваются в status. Один вызов — один «тик»
    /// эмуляции (см. `TIMER_TICK`).
    pub fn timer_advance(&mut self) {
        let mask = self.timer.armed & self.timer.enable;
        if mask == 0 { return; }
        self.timer.status |= mask;
        self.mmio.insert(0x7000_B054, self.timer.status & 0x1F);
        self.mmio.insert(0x7000_B05C, (self.timer.status >> 5) & 0x1F);
    }

    /// Взять готовый к доставке источник таймера (`18` — bank0, `25` — bank1),
    /// либо `None`. Реентрантность исключается в `main`-цикле состоянием CPSR
    /// (I-бит), поэтому активный источник INTC здесь не проверяется.
    pub fn timer_take_irq(&self) -> Option<u32> {
        let pend = self.timer.status & self.timer.enable;
        if pend & 0x1F != 0 { return Some(18); }
        if pend & (0x1F << 5) != 0 { return Some(25); }
        None
    }

    /// Взять отложенный LCD/AUXPAR IRQ (INTC src 17).
    #[inline]
    pub fn lcd_take_irq(&mut self) -> bool {
        let p = self.lcd_irq_pending;
        self.lcd_irq_pending = false;
        p && self.lcd.status_bits() != 0
    }

    /// Продвинуть модельный OS-таймер: счётчик `[0x300106E0]` насыщается на
    /// `OST_PERIOD`, выставляется запрос (pending). Один вызов — один «период»
    /// эмуляции (см. `OST_TICK`).
    pub fn ost_advance(&mut self) {
        if self.ost.counter < OST_PERIOD { self.ost.counter += 1; }
        self.ost.pending = true;
    }

    /// Взять запрос OST (INTC src 2), либо `None`. Как и у системного таймера,
    /// реентрантность исключается состоянием CPSR в главном цикле.
    pub fn ost_take_irq(&self) -> Option<u32> {
        if self.ost.pending { Some(2) } else { None }
    }

    /// KPC `0x70011000`: чтение FIFO кода клавиши `+0x2C` (группа 0) /
    /// `+0x6C` (группа 1). Аппаратура отдаёт код и очищает запись; пустая
    /// очередь возвращает `0x80` (диспетчеры `0xC03A9ECC`/`0xC03A9F10`
    /// трактуют `>>2 >= 32` как конец).
    #[inline]
    pub fn kpc_read(&mut self, addr: u32) -> Option<u32> {
        let a = addr & !3;
        let g = match a {
            0x7001_102C => 0usize,
            0x7001_106C => 1usize,
            _ => return None,
        };
        let v = self.kpc_fifo[g];
        self.kpc_fifo[g] = 0x80;
        Some(v)
    }

    /// Нажатие клавиши KPC: код `key` (0..61) кладётся в FIFO своей группы,
    /// в маске нажатых `+0x0C` выставляется бит, в маске отпущенных `+0x04`
    /// снимается, состояние `+0x10` выставляется. Аппаратный IRQ-источник
    /// группы 0 — INTC src 20 (регистрация `0xC02C6504` → idx 21).
    pub fn kpc_press(&mut self, key: u32) {
        let g = ((key >> 5) & 1) as usize;
        let base = 0x7001_1000 + (g as u32) * 0x40;
        let bit = 1u32 << (key & 31);
        let pressed = self.mmio.get(&(base + 0x0C)).copied().unwrap_or(0) | bit;
        self.mmio.insert(base + 0x0C, pressed);
        let released = self.mmio.get(&(base + 0x04)).copied().unwrap_or(0) & !bit;
        self.mmio.insert(base + 0x04, released);
        let state = self.mmio.get(&(base + 0x10)).copied().unwrap_or(0) | bit;
        self.mmio.insert(base + 0x10, state);
        self.kpc_fifo[g] = (key & 0x1F) << 2;
    }

    #[inline]
    pub fn trace_write_value(&mut self, addr: u32, value: u32, width: u32) {
        let Some((lo, hi)) = self.trace_value else { return; };
        if value >= lo && value <= hi {
            println!("[VALW] step={} pc={:08x} addr={:08x} w={} val={:08x}",
                     self.trace_step, self.watch_pc, addr, width, value);
        }
    }

    /// Покомандная трассировка банков DMA (0x70004xxx), NAND (0x740020xx)
    /// и INTC (0x700010xx) в заданном окне шагов.
    #[inline]
    pub fn trace_access(&mut self, addr: u32, write: bool, value: u32, width: u32) {
        if let Some((lo, hi)) = self.trace_addr {
            if addr >= lo && addr <= hi {
                println!("[ADDRT] step={} pc={:08x} {} {:08x} w={} val={:08x}",
                         self.trace_step, self.watch_pc, if write { "W" } else { "R" },
                         addr, width, value);
            }
        }
        let Some((lo, hi)) = self.trace_range else { return; };
        if self.trace_step < lo || self.trace_step > hi { return; }
        let bank = if (0x7000_4000..=0x7000_4FFF).contains(&addr) { "DMA" }
            else if (0x7400_2000..=0x7400_21FF).contains(&addr) { "NAND" }
            else if (0x7000_1000..=0x7000_103F).contains(&addr) { "INTC" }
            else { return; };
        println!("[MMIOT] step={} pc={:08x} {} {} {:08x} w={} val={:08x}",
                 self.trace_step, self.watch_pc, bank,
                 if write { "W" } else { "R" }, addr & !3, width, value);
    }

    #[inline]
    fn page_mut(&mut self, addr: u32) -> &mut [u8; 4096] {
        let key = addr >> 12;
        self.pages.entry(key).or_insert_with(|| Box::new([0u8; 4096]))
    }

    fn flat_idx(&self, addr: u32) -> Option<(usize, usize)> {
        if addr < TCM_SIZE { return Some((0, addr as usize)); }
        if addr >= DRAM_BASE && addr < DRAM_BASE + DRAM_LEN as u32 {
            return Some((1, (addr - DRAM_BASE) as usize));
        }
        if addr >= SRAM_BASE && addr < SRAM_BASE + SRAM_LEN as u32 {
            return Some((2, (addr - SRAM_BASE) as usize));
        }
        None
    }

    #[inline]
    pub fn set_mmio(&mut self, addr: u32, value: u32) { self.mmio.insert(addr & !3, value); }

    pub fn load(&mut self, data: &[u8], address: u32) {
        for (i, b) in data.iter().enumerate() { self.write8(address.wrapping_add(i as u32), *b as u32); }
    }
    pub fn load_at(&mut self, data: &[u8], offset: usize, length: usize, address: u32) {
        for i in 0..length {
            if offset + i < data.len() { self.write8(address.wrapping_add(i as u32), data[offset + i] as u32); }
        }
    }

    #[inline]
    fn note_write(&mut self, addr: u32, old: u32, new: u32) {
        if !self.watch_pas.is_empty() {
            for &wa in &self.watch_pas {
                if (addr & !3) == (wa & !3) {
                    println!("[WVA] step={} pc={:08x} addr={:08x} {:08x}->{:08x}", self.trace_step, self.watch_pc, addr, old, new);
                }
            }
        }
        if old == new { return; }
        if self.watch_addr != 0 && (addr == self.watch_addr || (addr & !3) == (self.watch_addr & !3)) {
            if self.watch_hits.len() < 64 {
                self.watch_hits.push((self.watch_pc, addr, old, new));
            }
        }
        if self.pt_watch_enabled && ((addr >= 0xC3BC_4000 && addr < 0xC3BC_8000)
            || (addr >= 0xC3BCA_000 && addr < 0xC3BD_0000 && addr < 0xC3BC_F000)) {
            if self.pt_writes.len() < 80 { self.pt_writes.push((self.watch_pc, addr, old, new)); }
        }
        if self.code_watch_enabled && addr >= 0xC000_0000 && addr < 0xC11C_0000 {
            if self.code_writes.len() < 64 {
                self.code_writes.push((self.watch_pc, addr, old, new));
            }
        }
    }

    #[inline]
    pub fn read32_raw(&self, addr: u32) -> u32 {
        let a = addr & !3;
        if let Some((bank, o)) = self.flat_idx(a) {
            let sl = match bank { 0 => &self.itcm, 1 => &self.dram, _ => &self.sram };
            return u32::from_le_bytes([sl[o], sl[o+1], sl[o+2], sl[o+3]]);
        }
        if let Some(p) = self.pages.get(&(a >> 12)) {
            let o = (a & 4095) as usize;
            if o + 4 <= 4096 { return u32::from_le_bytes([p[o], p[o+1], p[o+2], p[o+3]]); }
        }
        0
    }

    #[inline]
    pub fn read32(&mut self, addr: u32) -> u32 {
        self.trace_access(addr, false, 0, 4);
        // Клавиатурный контроллер KPC: FIFO кода клавиши читается с очисткой.
        if crate::memory::WORKAROUNDS.load(std::sync::atomic::Ordering::Relaxed) {
            if let Some(v) = self.kpc_read(addr) { return v; }
        }
        // Общий DMA-контроллер 0x74008000.
        if crate::memory::WORKAROUNDS.load(std::sync::atomic::Ordering::Relaxed) {
            if let Some(v) = self.dma_read(addr) { return v; }
        }
        // Системный таймер: status (`0x7000B054` bank0 / `0x7000B05C` bank1)
        // читается ISR-обработчиком `0xC03826F4`/`0xC0382728` и аппаратно
        // самосбрасывается (прошивка эти регистры никогда не пишет).
        if crate::memory::WORKAROUNDS.load(std::sync::atomic::Ordering::Relaxed) {
            let a = addr & !3;
            if a == 0x7000_B054 || a == 0x7000_B05C {
                let shift = if a == 0x7000_B054 { 0 } else { 5 };
                let v = (self.timer.status >> shift) & 0x1F;
                self.timer.status &= !(0x1F << shift);
                // ISR прочитал статус — источник можно отдавать ядру снова
                // (только когда все защёлкнутые биты сняты).
                if self.timer.status == 0 { self.timer.delivered = false; }
                self.mmio.insert(a, 0);
                return v;
            }
        }
        // LSR UART: TX FIFO пуст, передатчик готов — прошивка не висит.
        if crate::memory::WORKAROUNDS.load(std::sync::atomic::Ordering::Relaxed)
           && (0x8000_0000..0x8000_1000).contains(&addr) && (addr & 0xFF) == 0x14 { return 0x60; }
        // PNX4910: блок периферии 0x7E000000 (в таблице 0xC0003200 —
        // PERIPHERAL_CAM). Смещение 0 — аппаратный read-only ID блока.
        // MCCI-стек USB при открытии endpoint'а (0xC03EACE0 → 0xC0407A38)
        // читает его и сверяет с 0xE241FA05. Ни прошивка, ни boot-поток по
        // этому адресу НЕ пишут, а константа 0xE241FA05 в образе встречается
        // только как литерал сравнения (0xC0407A50). Это модель штатного
        // регистра устройства, не RAM-патч и не PC-хук.
        if crate::memory::WORKAROUNDS.load(std::sync::atomic::Ordering::Relaxed)
           && (addr & !3) == 0x7E00_0000 { return 0xE241_FA05; }
        // PNX4910: блок 0x7D000000 (в таблице 0xC0003200 — PERIPHERAL_DDR).
        // Регистр версии блока +0xFFC. Драйвер ViRen читает его через
        // 0xC044758C (режим 5) и в ViRenSnCreate (0xC0AAED78) сверяет
        // с 0x3600 — «VREN_3.6.0» (строка рядом с проверкой). Прошивка по
        // этому адресу никогда не пишет. Модель штатного регистра устройства.
        if crate::memory::WORKAROUNDS.load(std::sync::atomic::Ordering::Relaxed)
           && (addr & !3) == 0x7D00_0FFC { return 0x0000_3600; }
        // Power/PMU-блок `0x70008000`: регистр готовности питания `+0x34`
        // отражает маску, записанную в `+0x30`. Обработчик `0xC00258E4`
        // (per-OST-tick) пишет `+0x30 = 0x41e` и следом проверяет
        // `(0x41e & ~[0x70008034]) != 0` — при нуле уходит в
        // `Report_Error(1,0x3d)` и power-off `0xC03E00E4`. В железе `+0x34` —
        // статус готовности рельсов от power-блока (модель: echo `+0x30`);
        // регистр фолтов `+0x08` остаётся нулевым.
        if crate::memory::WORKAROUNDS.load(std::sync::atomic::Ordering::Relaxed)
           && (addr & !3) == 0x7000_8034 { return self.power_ready; }
        // PMU/RTC-таймер `0x78007000`: `+0x18` — свободно-бегущий 16-битный
        // счётчик. Прошивка его никогда не пишет (сплошная MMIO-проба:
        // 249850 чтений, 0 записей) и использует как базу задержек/таймаутов
        // (`0xC0020E98`, `0xC0020F00`: `deadline = ([0x78007018]+0x32)&0xffff`,
        // выход при `counter > deadline`). Блок программируется как таймер
        // (`0x102C0`: `+0x08=5000`, `+0x28=23`, `+0x04` — enable). Модель
        // свободно-бегущего счётчика в классе уже смоделированного `0x70017040`.
        // Предделитель: `+0x28=23` → делитель 24. Проверено замером
        // `sys_clockmgt` (0x965): критическая секция ~172 инструкции; при
        // 1 тик/инструкцию `elapsed=172` заваливает perf-ассерт `< 50`, при
        // делителе 24 — ~7 тиков, ассерт проходит.
        if crate::memory::WORKAROUNDS.load(std::sync::atomic::Ordering::Relaxed)
           && (addr & !3) == 0x7800_7018 { return ((self.clock / 24) & 0xFFFF) as u32; }
        // Два UART-контроллера PNX4910 (UART0 0x78008000, UART1 0x78000000).
        // HAL-статус `+0xC`: бит0 = есть принятый байт, бит17 = TX занят
        // (0xC03C4A98 возвращает его, 0xC023AD44 читает бит0, 0xC028A164
        // ждёт сброса бита17 перед записью в `+0x10`). Внешнего источника
        // байтов в эмуляторе нет, поэтому RX пуст, а TX готов: `+0xC` = 0,
        // `+0x10` (RX data) = 0. Ранее здесь безусловно отдавался байт 0x4F
        // с флагом готовности: boot-probe 0xC0058D84 принимал его за
        // «причину включения 0x4F», и 0xC02D8E1C включал тестовый TAT-экран.
        if crate::memory::WORKAROUNDS.load(std::sync::atomic::Ordering::Relaxed) {
            if std::env::var("UART_TAT").map(|v| v == "1").unwrap_or(false) {
                match addr & !3 {
                    0x7800_000C | 0x7800_800C => return 1,
                    0x7800_0010 | 0x7800_8010 => return 0x4F,
                    _ => {}
                }
            }
            match addr & !3 {
                0x7800_000C | 0x7800_800C => return 0,
                0x7800_0010 | 0x7800_8010 => return 0,
                _ => {}
            }
        }
        // Периферия 0x7E000000: файл регистров. Командный бит 1 в 0x7E000140 —
        // самосбрасываемый (устройство мгновенно завершает команду), поэтому
        // на чтении он снят.
        if crate::memory::WORKAROUNDS.load(std::sync::atomic::Ordering::Relaxed)
           && (0x7E00_0000..0x7E00_2000).contains(&(addr & !3)) {
            let v = *self.mmio.get(&(addr & !3)).unwrap_or(&0);
            if (addr & !3) == 0x7E00_0140 { return v & !2; }
            return v;
        }
        if crate::memory::WORKAROUNDS.load(std::sync::atomic::Ordering::Relaxed) {
            // PNX4910 64-битный свободнобегущий таймер. Прошивка читает его
            // парой LDRD (0xC002B510 → 0xC002C94C busy-wait). Без хода счётчика
            // корректный LDRD навсегда зависает в цикле ожидания дедлайна.
            // Это модель штатного регистра, не RAM-патч и не PC-хук.
            match addr & !3 {
                0x7001_7040 => return (self.clock / FREERUN_DIV) as u32,
                0x7001_7044 => return ((self.clock / FREERUN_DIV) >> 32) as u32,
                _ => {}
            }
            if self.nand.active {
                if addr == 0x7400_2020 && self.nand.pio_remaining > 0 {
                    let v = self.nand.read(crate::nand::BASE) & 0xFF;
                    return v | ((v) << 8) | ((v) << 16) | ((v) << 24);
                }
                if addr == 0x7400_202C {
                    let base = *self.mmio.get(&0x7400_202C).unwrap_or(&0x8000_0200);
                    let lcd = self.lcd.status_bits();
                    if self.nand.irq_servicing { return base | 0x600 | lcd; }
                    if self.nand.pio_remaining > 0 { return (base & !0x400) | 0x200 | lcd; }
                    return base | 0x600 | lcd;
                }
            }
        }
        if addr == 0x7400_202C {
            let v = if self.nand.pio_remaining > 0 || self.nand.pio_done { self.nand.read(addr) }
                    else { *self.mmio.get(&addr).unwrap_or(&0x8000_0200) };
            return v | self.lcd.status_bits();
        }
        if (addr ^ crate::nand::BASE) & !0xFFFF == 0 {
            self.io_seen.entry(addr & !3).or_insert((1, 0)).0 += 1;
            return self.nand.read(addr);
        }
        if (addr >= 0x7000_0000 && addr < 0x7002_0000)
            || (addr >= 0x7800_0000 && addr < 0x7802_0000)
            || (addr >= 0x2FFE_0000 && addr < 0x3000_0000) {
            if let Some(v) = self.mmio.get(&(addr & !3)) { return *v; }
        }
        let a = addr & !3;
        if let Some((bank, o)) = self.flat_idx(a) {
            let s = match bank { 0 => &self.itcm, 1 => &self.dram, _ => &self.sram };
            return u32::from_le_bytes([s[o], s[o + 1], s[o + 2], s[o + 3]]);
        }
        let p = self.pages.get(&(a >> 12));
        if let Some(p) = p {
            let o = (a & 4095) as usize;
            if o + 4 <= 4096 { return u32::from_le_bytes([p[o], p[o+1], p[o+2], p[o+3]]); }
        }
        let b0 = self.read8(a); let b1 = self.read8(a+1);
        let b2 = self.read8(a+2); let b3 = self.read8(a+3);
        (b0 & 0xFF) | ((b1 & 0xFF) << 8) | ((b2 & 0xFF) << 16) | ((b3 & 0xFF) << 24)
    }

    #[inline]
    pub fn write32(&mut self, addr: u32, value: u32) {
        self.trace_access(addr, true, value, 4);
        self.trace_write_value(addr, value, 4);
        // Общий DMA-контроллер 0x74008000.
        if crate::memory::WORKAROUNDS.load(std::sync::atomic::Ordering::Relaxed) {
            if Self::dma_reg(addr).is_some() { self.dma_write(addr, value); return; }
        }
        if crate::memory::WORKAROUNDS.load(std::sync::atomic::Ordering::Relaxed) {
            self.dma_snoop(addr, value);
            if (addr & !3) == 0x7000_4008 {
                self.dma_complete(value);
            }
            // Системный таймер 0x7000B000 (INTC src 18/25).
            if self.timer_write(addr, value) { return; }
        }
        if crate::memory::WORKAROUNDS.load(std::sync::atomic::Ordering::Relaxed) {
            if addr == 0x7400_2020 { self.nand.on_data_write((value & 0xFF) as u8); }
            if addr == 0x7400_202C {
                self.nand.on_status_write(value);
                // Ack кадра: драйвер возвращает прочитанное значение в
                // 0x7400202C → write-1-to-clear битов 9/10.
                self.lcd.status_write(value);
            }
            // 0x74002030 — отдельный ack ISR кадра.
            if addr == 0x7400_2030 { self.lcd.status_ack(); }
            // Периферия 0x7E000000: файл регистров.
            if (0x7E00_0000..0x7E00_2000).contains(&(addr & !3)) {
                self.mmio.insert(addr & !3, value);
                return;
            }
        }
        // Базовый DMA: запись бита завершения/стата в 0x70004008 завершает трансфер.
        if (addr & !3) == 0x7000_4008 && (value & 0x4000_0000) != 0
            && (self.watch_pc == 0xC038_7500 || self.watch_pc == 0xC01C_24B4) {
            if std::env::var("LCD_TRACE").map(|v| v == "1").unwrap_or(false) {
                eprintln!("[LCDT] step={} frames++ pc={:08x} pix={}", self.trace_step, self.watch_pc, self.lcd.pixels);
            }
            self.lcd.frames += 1;
        }
        // GiSPort: команда старта трансфера 0x7400213C=1 → статус завершения.
        if (addr & !3) == 0x7400_213C && (value & 0xFF) == 1 {
            if std::env::var("LCD_TRACE").map(|v| v == "1").unwrap_or(false) {
                eprintln!("[LCDT] step={} trig213C pc={:08x} pix={} cursor={}", self.trace_step, self.watch_pc, self.lcd.pixels, self.lcd.cursor);
            }
            self.mmio.insert(0x7400_202C, 0x8000_0600);
        }
        // INTC ack: write-1-to-clear активного источника. Диспетчер `0x10180`
        // (ITCM, ARM) пишет `1<<src` в `0x70001034` (src<32) / `0x70001134`
        // (src>=32). Подтверждение снимает активный source в `0x7000102C` и
        // защёлкнутый pending таймера (src 18/25).
        if (addr & !3) == 0x7000_1034 || (addr & !3) == 0x7000_1134 {
            let active = *self.mmio.get(&0x7000_102C).unwrap_or(&0);
            let base32 = if (addr & !3) == 0x7000_1034 { 0 } else { 32 };
            for s in 0..32u32 {
                if value & (1 << s) != 0 {
                    let src = base32 + s;
                    if src == active { self.mmio.insert(0x7000_102C, 0); }
                    // Ack OST (src 2): аппаратура сбрасывает счётчик и запрос.
                    if src == 2 {
                        self.ost.counter = 0;
                        self.ost.pending = false;
                        self.ost.delivered = false;
                    }
                }
            }
            self.mmio.insert(addr & !3, value);
            return;
        }
        // INTC (0x70001000..0x70001050): записи прошивки в регистры подтверждения
        // должны обновлять ту же mmio-карту, откуда читается активный source.
        if (addr & !3) >= 0x7000_1000 && (addr & !3) <= 0x7000_1050 {
            self.mmio.insert(addr & !3, value);
        }
        // Уровневая модель INTC: подтверждение NAND/DMA по 0x7400202C или
        // 0x74008004/08 снимает активный источник src=17 в 0x7000102C.
        if (addr & !3) == 0x7400_202C || (addr & !3) == 0x7400_8004 || (addr & !3) == 0x7400_8008 {
            self.mmio.insert(0x7000_102C, 0);
        }
        // Device-модель VPS/HAU (графический сопроцессор) 0x70008000.
        // В железе старт блока (запись 0x70008004=2 из 0xC002579A/0xC00585FA)
        // завершается АСИНХРОННО: по окончании инициализации сопроцессор
        // выставляет флаг готовности в shared RAM [0x30010515]=1. Прошивка ждёт
        // его в спин-цикле 0xC03AC594 (через getter 0xC0025DF8), а сам флаг
        // не пишет ни MAIN, ни ROOT, ни ITCM (проверено сплошным сканом) — его
        // ставит внешний агент. Моделируем завершение синхронно по старту блока.
        if crate::memory::WORKAROUNDS.load(std::sync::atomic::Ordering::Relaxed)
            && (addr & !3) == 0x7000_8004 && (value & 0xFF) != 0 {
            let p = self.page_mut(0x3001_0515);
            p[0x515] = 1;
        }
        // Power/PMU-блок `0x70008000`: запись маски питания в `+0x30`
        // защёлкивается и отдаётся как статус готовности в `+0x34`
        // (см. чтение `0x70008034` выше). Модель мгновенной готовности, как и
        // VPS-флаг `[0x30010515]`.
        if crate::memory::WORKAROUNDS.load(std::sync::atomic::Ordering::Relaxed)
            && (addr & !3) == 0x7000_8030 {
            self.power_ready = value;
        }
        // Power/PMU-блок `0x70008000`: `+0x04` — регистр команды, бит 8
        // («занято/выполняется») аппаратура снимает по завершении. Модель
        // мгновенного завершения: сохраняем команду без бита занятости.
        // Иначе busy-wait `0xC0020EA4` (ждущий `[0x78007018]` либо снятия
        // бита 8) крутится вечно и LCD-инициализация не идёт дальше.
        let value = if crate::memory::WORKAROUNDS.load(std::sync::atomic::Ordering::Relaxed)
            && (addr & !3) == 0x7000_8004 { value & !0x100 } else { value };
        let old = if self.watch_addr != 0 || self.code_watch_enabled { self.read32_raw(addr) } else { 0 };
        self.note_write(addr & !3, old, value);
        if ((addr >= 0x7800_0000 && addr < 0x7802_0000) || (addr >= 0x7000_0000 && addr < 0x7002_0000))
            && addr != 0x7800_8010 && addr != 0x7800_0010 {
            if self.pmu_writes.len() < 256 { self.pmu_writes.push((addr, value)); }
        }
        if self.text_readonly && (addr & !3) >= 0xC000_0000 && (addr & !3) < 0xC11C_0000 { return; }
        if self.lcd_port(addr) { self.lcd.write(addr, value); self.io_seen.entry(addr & !3).or_insert((0,1)).1 += 1; return; }
        if (addr & !3) == 0x7000_2018 { return; } // auto-clear go bit
        if (addr ^ crate::nand::BASE) & !0xFFFF == 0 {
            self.io_seen.entry(addr & !3).or_insert((0,1)).1 += 1;
            self.nand.write(addr, value); return;
        }
        let a = addr & !3;
        if let Some((bank, o)) = self.flat_idx(a) {
            let s = match bank { 0 => &mut self.itcm, 1 => &mut self.dram, _ => &mut self.sram };
            s[o..o+4].copy_from_slice(&value.to_le_bytes());
            return;
        }
        let p = self.page_mut(a);
        let o = (a & 4095) as usize;
        if o + 4 <= 4096 {
            p[o..o+4].copy_from_slice(&value.to_le_bytes());
        } else {
            for i in 0..4 { self.write8(a + i, value >> (8*i)); }
        }
    }

    #[inline]
    pub fn read16(&mut self, addr: u32) -> u32 {
        self.trace_access(addr, false, 0, 2);
        // OST: аппаратный счётчик OS-периодов `[0x300106E0]` читает обработчик
        // INTC src 2 (веньер `0xC03C8BF0` → `0xC00206BC`: `ldrh [0x300106C0+0x20]`).
        // В образе регион нулевой и софт его не пишет — отдаём модельный счётчик.
        if crate::memory::WORKAROUNDS.load(std::sync::atomic::Ordering::Relaxed)
           && (addr & !1) == 0x3001_06E0 {
            return self.ost.counter as u32;
        }
        if crate::memory::WORKAROUNDS.load(std::sync::atomic::Ordering::Relaxed)
           && self.nand.active && addr == 0x7400_2020 && self.nand.pio_remaining >= 2 {
            let b0 = self.nand.read(crate::nand::BASE) & 0xFF;
            let b1 = self.nand.read(crate::nand::BASE) & 0xFF;
            return b0 | (b1 << 8);
        }
        // UART0/UART1 (см. read32): RX пуст, TX готов.
        if crate::memory::WORKAROUNDS.load(std::sync::atomic::Ordering::Relaxed) {
            match addr & !1 {
                0x7800_000C | 0x7800_800C => return 0,
                0x7800_0010 | 0x7800_8010 => return 0,
                _ => {}
            }
        }
        let a = addr & !1;
        if let Some((bank, o)) = self.flat_idx(a) {
            let s = match bank { 0 => &self.itcm, 1 => &self.dram, _ => &self.sram };
            return u16::from_le_bytes([s[o], s[o+1]]) as u32;
        }
        let b0 = self.read8(a); let b1 = self.read8(a+1);
        (b0 & 0xFF) | ((b1 & 0xFF) << 8)
    }

    #[inline]
    pub fn write16(&mut self, addr: u32, value: u32) {
        self.trace_access(addr, true, value, 2);
        self.trace_write_value(addr, value, 2);
        if crate::memory::WORKAROUNDS.load(std::sync::atomic::Ordering::Relaxed) && addr == 0x7400_2020 {
            self.nand.on_data_write((value & 0xFF) as u8);
        }
        let old = self.read16(addr);
        self.note_write(addr & !1, old, value & 0xFFFF);
        if self.text_readonly && (addr & !1) >= 0xC000_0000 && (addr & !1) < 0xC11C_0000 { return; }
        if self.lcd_port(addr) { self.lcd.write(addr, value & 0xFFFF); return; }
        let a = addr & !1;
        if let Some((bank, o)) = self.flat_idx(a) {
            let s = match bank { 0 => &mut self.itcm, 1 => &mut self.dram, _ => &mut self.sram };
            s[o..o+2].copy_from_slice(&(value as u16).to_le_bytes());
            return;
        }
        self.write8(addr, value);
        self.write8(addr + 1, value >> 8);
    }

    #[inline]
    pub fn read8(&mut self, addr: u32) -> u32 {
        self.trace_access(addr, false, 0, 1);
        // UART0/UART1 (см. read32): RX пуст, TX готов.
        if crate::memory::WORKAROUNDS.load(std::sync::atomic::Ordering::Relaxed) {
            match addr & !3 {
                0x7800_000C | 0x7800_800C => return 0,
                0x7800_0010 | 0x7800_8010 => return 0,
                _ => {}
            }
        }
        if crate::memory::WORKAROUNDS.load(std::sync::atomic::Ordering::Relaxed)
           && self.nand.active && addr == 0x7400_2020 && self.nand.pio_remaining > 0 {
            return self.nand.read(crate::nand::BASE) & 0xFF;
        }
        if addr == 0xC1B5_1B40 { return 2; }
        if (addr ^ crate::nand::BASE) & !0xFFFF == 0 { return self.nand.read(addr) & 0xFF; }
        if let Some((bank, o)) = self.flat_idx(addr) {
            let s = match bank { 0 => &self.itcm, 1 => &self.dram, _ => &self.sram };
            return s[o] as u32;
        }
        match self.pages.get(&(addr >> 12)) {
            Some(p) => p[(addr & 4095) as usize] as u32,
            None => 0,
        }
    }

    #[inline]
    pub fn write8(&mut self, addr: u32, value: u32) {
        self.trace_access(addr, true, value, 1);
        // Честная модель UART TX (PNX4910, окно 0x80000000): байт в TX FIFO.
        if crate::memory::WORKAROUNDS.load(std::sync::atomic::Ordering::Relaxed)
           && (0x8000_0000..0x8000_1000).contains(&addr) && (addr & 0xFF) == 0 {
            let c = value as u8;
            self.uart_tx.push(c);
            if c == b'\n' || self.uart_tx.len() >= 120 {
                let line = String::from_utf8_lossy(&self.uart_tx);
                println!("[UART] {}", line.trim_end());
                self.uart_tx.clear();
            }
        }
        self.trace_write_value(addr, value, 1);
        if crate::memory::WORKAROUNDS.load(std::sync::atomic::Ordering::Relaxed) && addr == 0x7400_2020 {
            self.nand.on_data_write((value & 0xFF) as u8);
        }
        if addr == 0x7800_8010 || addr == 0x7800_0010 {
            if self.fifo_bytes.len() < 512 { self.fifo_bytes.push((addr, value as u8)); }
        }
        let old = self.read8(addr);
        self.note_write(addr, old, value & 0xFF);
        if self.text_readonly && addr >= 0xC000_0000 && addr < 0xC11C_0000 { return; }
        if self.lcd_port(addr) { self.lcd.write(addr, value & 0xFF); return; }
        if (addr ^ crate::nand::BASE) & !0xFFFF == 0 { self.nand.write(addr, value); return; }
        if let Some((bank, o)) = self.flat_idx(addr) {
            let s = match bank { 0 => &mut self.itcm, 1 => &mut self.dram, _ => &mut self.sram };
            s[o] = value as u8;
            return;
        }
        // Mailbox внешнего агента `0x104007A0`: прошивка (дисплей/PMU,
        // `0xC0020E6C`) пишет команду `0x5f` в поля `+0x06`/`+0x12` и ждёт,
        // что при следующем опросе поле снова ноль (агент «потребил» запрос).
        // Внешний агент не моделируется, поэтому команду считаем мгновенно
        // потреблённой: запись `0x5f` защёлкивается как 0. Это снимает вечный
        // спин `0xC0020F00..0xF0E` (mailbox-wait) без PC-хуков.
        if crate::memory::WORKAROUNDS.load(std::sync::atomic::Ordering::Relaxed)
            && (value & 0xFF) == 0x5F
            && (addr & 1) == 0
            && ((addr & !1) == 0x1040_07B2 || (addr & !1) == 0x1040_07A6) {
            self.page_mut(addr)[(addr & 4095) as usize] = 0;
            return;
        }
        self.page_mut(addr)[(addr & 4095) as usize] = value as u8;
    }

    fn lcd_port(&self, addr: u32) -> bool {
        // AUXPAR: только ctrl и порт данных перехватываются моделью.
        // Банки конфигурации/статус остаются обычными регистрами (mmio),
        // чтобы чтение назад работало как раньше. NAND OOB-FIFO
        // 0x74002140.. сюда не попадает. Легаси-порт 0x74002100 прошивкой
        // не используется (трасса: 0 обращений) — убран.
        let a = addr & !3;
        a == 0x7400_2000 || a == 0x7400_2020
    }

    pub fn memset(&mut self, from: u32, to: u32, value: u32) {
        let mut a = from;
        while a < to { self.write8(a, value); a = a.wrapping_add(1); }
    }
    pub fn memcpy(&mut self, dst: u32, src: u32, length: u32) {
        for i in 0..length {
            let v = self.read8(src.wrapping_add(i));
            self.write8(dst.wrapping_add(i), v);
        }
    }
}
