//! Модель AUXPAR-контроллера ЖКИ PNX4910 (`0x74002000`), 240x320 RGB565.
//!
//! Карта регистров восстановлена по дизассемблеру прошивки
//! (`0xC03874A4` — enable, `0xC033C600` — поток в FIFO, `0xC041B2F8` — ISR):
//!
//! | адрес            | смысл                                             |
//! |------------------|---------------------------------------------------|
//! | `0x74002000`     | глобальный ctrl; бит 0 — enable                   |
//! | `0x74002004+idx*4` | банк конфигурации каналов #0                    |
//! | `0x74002104+idx*4` | банк конфигурации каналов #1                    |
//! | `0x74002020`     | порт данных (32-бит)                              |
//! | `0x74002024`     | дескриптор                                        |
//! | `0x74002028`     | аргумент дескриптора                              |
//! | `0x7400202C`     | статус (ISR проверяет биты 9 и 10)                |
//! | `0x74002030`     | ack                                               |
//! | `0x7400213C`     | триггер                                           |
//!
//! В железе `0x74002020` — порт данных параллельного интерфейса панели.
//! Точный формат слова не задокументирован. Наблюдения Этапа 2 показали, что
//! на этой шине идёт gamma/init-поток (таблицы калибровки), а не пиксели,
//! поэтому сырые 32-битные слова только фиксируются в `stream`, а кадр
//! наполняется исключительно через `push()` (host-логотип `boot_screen`).
pub struct LcdController {
    pub frame: Vec<u16>,
    pub cursor: usize,
    /// Глобальный ctrl (0x74002000), включая бит enable.
    pub ctrl: u32,
    pub commands: u64,
    pub pixels: u64,
    pub frames: u64,
    /// Сырые 32-битные слова, отправленные в порт данных 0x74002020.
    pub stream: Vec<u32>,
    pub writes: Vec<(u32, u32)>, // последние записи для логов
    /// Защёлкнутый статус GiSPort `0x7400202C`: бит 9 (0x200) — трансфер
    /// завершён, бит 10 (0x400) — данные готовы. Драйвер панели опрашивает
    /// оба бита (0xC033C640..0xC033C6A6), а ISR `0xC041B2F8` завершает кадр,
    /// когда оба выставлены; подтверждение — запись прочитанного значения в
    /// `0x7400202C` (write-1-to-clear) и `0` в `0x74002030`.
    pub status: u32,
}

impl LcdController {
    pub fn new() -> Self {
        Self { frame: vec![0; 240 * 320], cursor: 0, ctrl: 0,
               commands: 0, pixels: 0, frames: 0, stream: Vec::new(), writes: Vec::new(),
               status: 0 }
    }

    pub fn reset(&mut self) {
        self.cursor = 0; self.ctrl = 0; self.commands = 0;
        self.pixels = 0; self.frames = 0; self.frame.fill(0); self.stream.clear();
        self.status = 0;
    }

    /// Начало полноэкранного трансфера панели: окно вывода — весь экран
    /// 240x320, поэтому курсор и счётчики текущего кадра сбрасываются.
    /// Мелкие частичные обновления до этого могли оставить курсор не в (0,0);
    /// полноэкранный кадр обязан начинаться с начала буфера. Счётчики
    /// отражают текущий (последний) кадр.
    pub fn begin_frame(&mut self) {
        self.cursor = 0;
        self.pixels = 0;
        self.frames = 0;
        self.frame.fill(0);
    }

    /// Устройство завершило трансфер панели: «готово» (0x200) + «данные
    /// готовы» (0x400). Вызывается по завершении DMA канала панели и по
    /// команде `0x7400213C=1`. Именно эти биты ждёт ISR кадра.
    pub fn transfer_done(&mut self) { self.status |= 0x600; }

    /// Биты готовности для чтения `0x7400202C` (не изменяют состояние).
    pub fn status_bits(&self) -> u32 { self.status & 0x600 }

    /// Запись в статус `0x7400202C`: write-1-to-clear (драйвер пишет обратно
    /// прочитанное значение, снимая биты 9/10).
    pub fn status_write(&mut self, value: u32) { self.status &= !(value & 0x600); }

    /// Подтверждение `0x74002030`: снимает защёлкнутый статус.
    pub fn status_ack(&mut self) { self.status &= !0x600; }

    pub fn write(&mut self, addr: u32, value: u32) {
        if self.writes.len() < 4096 { self.writes.push((addr, value)); }
        match addr & !3 {
            // Глобальный ctrl: бит 0 — enable (0xC03874BE), биты [17:0] —
            // слово конфигурации панели (0xC01C24B2 пишет 0x20000).
            0x7400_2000 => {
                if (value & 1) != (self.ctrl & 1) { self.commands += 1; }
                self.ctrl = value;
            }
            // Банки конфигурации каналов.
            0x7400_2004..=0x7400_201C | 0x7400_2104..=0x7400_211C => {
                self.commands += 1;
            }
            // Порт данных: только фиксируем сырой поток. Отрисовка сюда
            // намеренно не выполняется — на этой шине gamma/init-таблицы,
            // а не пиксели (вывод Этапа 2).
            0x7400_2020 => {
                if self.stream.len() < 1 << 16 { self.stream.push(value); }
            }
            // Дескриптор/аргумент/статус/ack/триггер — регистры управления.
            0x7400_2024 | 0x7400_2028 | 0x7400_202C | 0x7400_2030
                | 0x7400_203C | 0x7400_213C => {
                self.commands += 1;
            }
            _ => {}
        }
    }

    pub fn push(&mut self, rgb565: u16) {
        if self.cursor < self.frame.len() {
            self.frame[self.cursor] = rgb565;
            self.cursor += 1;
            self.pixels += 1;
            if self.cursor == self.frame.len() { self.frames += 1; self.cursor = 0; }
        }
    }

    pub fn test_pattern(&mut self) {
        for y in 0..320usize {
            let r = (y * 31 / 320) as u16;
            let g = (y * 63 / 320) as u16;
            let b = 31 - (y * 31 / 320) as u16;
            for x in 0..240usize {
                let border = x < 4 || x >= 236 || y < 4 || y >= 316;
                self.frame[y * 240 + x] = if border { 0xFFFF } else { (r << 11) | (g << 5) | b };
            }
        }
    }

    pub fn save_png(&self, path: &str) -> std::io::Result<()> {
        let w = 240usize; let h = 320usize;
        let mut raw = Vec::with_capacity((w * 3 + 1) * h);
        for y in 0..h {
            raw.push(0);
            for x in 0..w {
                let p = self.frame[y * w + x];
                let r = ((p >> 11) & 0x1F) as u8;
                let g = ((p >> 5) & 0x3F) as u8;
                let b = (p & 0x1F) as u8;
                raw.push((r << 3) | (r >> 2));
                raw.push((g << 2) | (g >> 4));
                raw.push((b << 3) | (b >> 2));
            }
        }
        let mut z = Vec::new();
        z.push(0x78); z.push(0x01);
        // stored deflate blocks
        let mut pos = 0;
        while pos < raw.len() {
            let n = (raw.len() - pos).min(65535);
            let final_block = (pos + n == raw.len()) as u8;
            z.push(final_block);
            z.extend_from_slice(&(n as u16).to_le_bytes());
            z.extend_from_slice(&(!(n as u16)).to_le_bytes());
            z.extend_from_slice(&raw[pos..pos + n]);
            pos += n;
        }
        // Adler-32: a = 1 + Σ byte, b = Σ a (running), по модулю 65521.
        // Раньше `b` накапливался из уже финального `a`, что давало верный
        // результат только для полностью нулевого кадра (тогда a == 1).
        let mut a = 1u32;
        let mut b = 0u32;
        for byte in &raw {
            a = (a + *byte as u32) % 65521;
            b = (b + a) % 65521;
        }
        z.extend_from_slice(&((b << 16) | a).to_be_bytes());

        let mut png = Vec::new();
        png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        let mut chunk = |kind: &[u8; 4], data: &[u8], out: &mut Vec<u8>| {
            out.extend_from_slice(&(data.len() as u32).to_be_bytes());
            out.extend_from_slice(kind);
            out.extend_from_slice(data);
            let mut crc_data = Vec::new(); crc_data.extend_from_slice(kind); crc_data.extend_from_slice(data);
            out.extend_from_slice(&crc32(&crc_data).to_be_bytes());
        };
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&(w as u32).to_be_bytes());
        ihdr.extend_from_slice(&(h as u32).to_be_bytes());
        ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
        chunk(b"IHDR", &ihdr, &mut png);
        chunk(b"IDAT", &z, &mut png);
        chunk(b"IEND", &[], &mut png);
        std::fs::write(path, png)
    }
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for b in data {
        crc ^= *b as u32;
        for _ in 0..8 {
            crc = if (crc & 1) != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
        }
    }
    !crc
}