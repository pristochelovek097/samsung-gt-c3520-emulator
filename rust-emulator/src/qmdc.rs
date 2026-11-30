//! QMDC/QMDU распаковщик .cla (бит-в-бит порт qmdc_decode2.py).
use std::fs;
use std::path::Path;

struct CBit<'a> { d: &'a [u8], nbits: u32, buf: u32, pos: usize }
impl<'a> CBit<'a> {
    fn new(d: &'a [u8]) -> Self { Self { d, nbits: 0, buf: 0, pos: 0 } }
    fn bit(&mut self) -> u32 {
        if self.nbits < 2 {
            let b = self.d.get(self.pos).copied().unwrap_or(0);
            self.buf = (self.buf << 8) | b as u32;
            self.pos += 1; self.nbits += 8;
        }
        self.nbits -= 1;
        (self.buf >> self.nbits) & 1
    }
}
struct Stream<'a> { d: &'a [u8], pos: usize }
impl<'a> Stream<'a> {
    fn new(d: &'a [u8]) -> Self { Self { d, pos: 0 } }
    fn byte(&mut self) -> Result<u8, ()> {
        let v = *self.d.get(self.pos).ok_or(())?; self.pos += 1; Ok(v)
    }
    fn u16le(&mut self) -> Result<u16, ()> {
        if self.pos + 2 > self.d.len() { return Err(()); }
        let v = u16::from_le_bytes([self.d[self.pos], self.d[self.pos + 1]]);
        self.pos += 2; Ok(v)
    }
    fn raw16(&mut self, n: usize) -> Result<Vec<u8>, ()> {
        if self.pos + n > self.d.len() { return Err(()); }
        let v = self.d[self.pos..self.pos + n].to_vec(); self.pos += n; Ok(v)
    }
}

pub struct Qmdc<'a> {
    global: [u16; 256],
    boot: &'a [u8],
}

impl<'a> Qmdc<'a> {
    pub fn new(boot: &'a [u8]) -> Self {
        let mut g = [0u16; 256];
        if boot.len() >= 0x9AB0 + 512 {
            for i in 0..256 {
                g[i] = u16::from_le_bytes([boot[0x9AB0 + i*2], boot[0x9AB0 + i*2 + 1]]);
            }
        }
        Self { global: g, boot }
    }

    fn decode(&self, c: &[u8], d: &[u8], lit: &[u8], b: usize) -> Result<Vec<u8>, ()> {
        let mut cb = CBit::new(c);
        let mut ds = Stream::new(d);
        let mut ls = Stream::new(lit);
        let mut out = ls.raw16(16)?;
        let mut dist: usize = 1;
        let dom = |out: &[u8], src: usize| -> u16 {
            if src < out.len().saturating_sub(1) {
                u16::from_le_bytes([out[src], out[src + 1]])
            } else { 0 }
        };
        while out.len() < b {
            if cb.bit() == 0 {
                if cb.bit() == 1 {
                    for _ in 0..8 {
                        let src = out.len().saturating_sub(2 * dist);
                        let v = dom(&out, src);
                        out.extend_from_slice(&v.to_le_bytes());
                    }
                } else {
                    out.extend_from_slice(&ls.raw16(16)?);
                }
                continue;
            }
            let flags = ds.byte()?;
            for ib in (0..8).rev() {
                if ib & 1 == 1 {
                    if cb.bit() == 1 {
                        // расстояние то же
                    } else if cb.bit() == 1 {
                        dist = ds.byte()? as usize;
                    } else {
                        dist = ls.u16le()? as usize;
                    }
                }
                let src = out.len().saturating_sub(2 * dist);
                let base = dom(&out, src);
                let v = if (flags >> ib) & 1 == 1 { base }
                    else if cb.bit() == 1 { ls.u16le()? }
                    else { self.global[ds.byte()? as usize] ^ base };
                out.extend_from_slice(&v.to_le_bytes());
                if out.len() >= b { break; }
            }
        }
        out.truncate(b);
        Ok(out)
    }

    fn is_magic(w: &[u8]) -> bool { w.len() >= 4 && (&w[..4] == b"QMDC" || &w[..4] == b"QMDU") }

    /// Декодирует один QMDC/QMDU-слот в `out`.
    fn unpack_slot(&self, slot: &[u8], out: &mut Vec<u8>) {
        if slot.len() < 8 { out.extend_from_slice(slot); return; }
        if &slot[..4] == b"QMDC" {
            let a = u32::from_le_bytes(slot[4..8].try_into().unwrap()) as usize;
            let b = u32::from_le_bytes(slot[8..12].try_into().unwrap()) as usize;
            let c = u32::from_le_bytes(slot[12..16].try_into().unwrap()) as usize;
            let d = u32::from_le_bytes(slot[16..20].try_into().unwrap()) as usize;
            let pay = &slot[0x14..(0x14 + a).min(slot.len())];
            let cs = &pay[..c.min(pay.len())];
            let ds = &pay[c.min(pay.len())..(c + d).min(pay.len())];
            let lit = &pay[(c + d).min(pay.len())..];
            match self.decode(cs, ds, lit, b) {
                Ok(v) => out.extend_from_slice(&v),
                Err(_) => out.extend_from_slice(slot),
            }
        } else if &slot[..4] == b"QMDU" {
            let n = u32::from_le_bytes(slot[4..8].try_into().unwrap()) as usize;
            let end = (8 + n).min(slot.len());
            out.extend_from_slice(&slot[8..end]);
        } else {
            out.extend_from_slice(slot);
        }
    }

    /// Распаковывает .cla-контейнер.
    ///
    /// Заголовок занимает 0x2000 байт, далее `u32[0]` байт полезной нагрузки,
    /// а `u32[6]` (по смещению 0x18) — размер распакованного образа.
    ///
    /// Полезная нагрузка бывает двух видов:
    ///
    ///   * **индексированный образ demand-paging** (PAGE1). Первое слово — число
    ///     страниц `N`; далее `N` групп по 16 байт, каждая группа описывает одну
    ///     страницу 0x1000 двумя парами `(длина_записи, смещение_записи)`.
    ///     Если обе пары совпадают, запись распаковывается один раз и занимает
    ///     всю страницу; иначе две записи дополняют друг друга до 0x1000.
    ///     Итоговый образ — `N` страниц подряд, обрезанный до `u32[6]`.
    ///   * **поток слотов** (MAIN/DSP/RAM): записи `QMDC`/`QMDU`/сырые лежат с
    ///     фиксированным шагом, а недописанный хвост упакован подряд.
    ///
    /// Вид определяется по данным, а не по имени файла.
    pub fn unpack_cla(&self, blob: &[u8]) -> Vec<u8> {
        if blob.len() < 0x2000 { return blob.to_vec(); }
        let size = u32::from_le_bytes(blob[0..4].try_into().unwrap()) as usize;
        let unc = u32::from_le_bytes(blob[0x18..0x1c].try_into().unwrap()) as usize;
        let payload_end = (0x2000 + size).min(blob.len());
        if payload_end <= 0x2000 { return Vec::new(); }
        let payload = &blob[0x2000..payload_end];

        // Индексированный образ начинается с размера таблицы, а не с записи.
        if !Self::is_magic(payload) {
            if let Some(img) = self.unpack_indexed(payload, unc) { return img; }
        }
        self.unpack_stream(payload)
    }

    /// Распаковка образа, разложенного по индексу demand-paging.
    ///
    /// `None` — если данные не похожи на такой индекс (тогда вызывающий код
    /// использует обычный поток слотов). Проверка полная: каждая запись должна
    /// лежать в границах полезной нагрузки и иметь согласованную длину.
    fn unpack_indexed(&self, p: &[u8], unc: usize) -> Option<Vec<u8>> {
        if p.len() < 4 { return None; }
        let rd = |o: usize| u32::from_le_bytes(p[o..o + 4].try_into().unwrap()) as usize;

        let n = rd(0);
        if n == 0 { return None; }
        let table_end = 4usize.checked_add(n.checked_mul(16)?)?;
        if table_end > p.len() { return None; }
        // N страниц по 0x1000; размер образа обязан лежать в последней странице.
        let total = n.checked_mul(0x1000)?;
        if unc == 0 || unc > total || unc <= total - 0x1000 { return None; }

        // Проверяем все дескрипторы до распаковки.
        for k in 0..n {
            let base = 4 + k * 16;
            for off in [0usize, 8] {
                let len = rd(base + off);
                let src = rd(base + off + 4);
                if len == 0 || src < table_end || src.checked_add(4)? > p.len() { return None; }
                let magic = &p[src..src + 4];
                if magic == b"QMDC" {
                    // У QMDC поле A (по +4) — полная длина записи.
                    if rd(src + 4) != len || src.checked_add(len)? > p.len() { return None; }
                } else if magic == b"QMDU" {
                    // У QMDU по +4 лежит размер данных, запись = 8 байт заголовка + n.
                    if 8 + rd(src + 4) != len || src.checked_add(len)? > p.len() { return None; }
                } else {
                    // Несжатая страница: ровно 0x1000 байт.
                    if len != 0x1000 || src.checked_add(len)? > p.len() { return None; }
                }
            }
        }

        let mut out = Vec::with_capacity(unc);
        for k in 0..n {
            let base = 4 + k * 16;
            let p0 = (rd(base), rd(base + 4));
            let p1 = (rd(base + 8), rd(base + 12));
            self.unpack_record(p, p0, &mut out);
            if p1 != p0 { self.unpack_record(p, p1, &mut out); }
        }
        out.truncate(unc);
        Some(out)
    }

    fn unpack_record(&self, p: &[u8], (len, src): (usize, usize), out: &mut Vec<u8>) {
        self.unpack_slot(&p[src..src + len], out);
    }

    /// Обычный поток слотов с необязательным упакованным хвостом.
    fn unpack_stream(&self, payload: &[u8]) -> Vec<u8> {
        // Позиция первой записи: всё до неё — служебный индекс.
        let Some(first) = (0..payload.len().saturating_sub(3))
            .find(|&i| Self::is_magic(&payload[i..])) else {
            // Контейнер без QMDC/QMDU (ROOT): данные лежат как есть.
            return payload.to_vec();
        };
        // Размер слота — расстояние до следующей записи (обе выровнены по слоту).
        let stride = (first + 4..payload.len().saturating_sub(3))
            .find(|&i| Self::is_magic(&payload[i..]))
            .map(|i| i - first)
            .filter(|&s| s >= 0x400)
            .unwrap_or(0x1000);

        let mut out = Vec::new();
        let mut off = first;
        while off + stride <= payload.len() {
            self.unpack_slot(&payload[off..off + stride], &mut out);
            off += stride;
        }
        // Хвост: записи упакованы подряд без выравнивания по слоту.
        while off + 8 <= payload.len() {
            let len = if &payload[off..off + 4] == b"QMDC" {
                u32::from_le_bytes(payload[off + 4..off + 8].try_into().unwrap()) as usize
            } else if &payload[off..off + 4] == b"QMDU" {
                8 + u32::from_le_bytes(payload[off + 4..off + 8].try_into().unwrap()) as usize
            } else {
                break;
            };
            let end = off.saturating_add(len).min(payload.len());
            self.unpack_slot(&payload[off..end], &mut out);
            if end <= off { break; }
            off = end;
        }
        out
    }

    pub fn unpack_bmp(&self, blob: &[u8]) -> Vec<u8> { self.unpack_cla(blob) }
}

pub fn parse_ref_lines(text: &str) -> Vec<u32> {
    text.lines().map(|l| u32::from_str_radix(l.trim(), 16).unwrap_or(0)).collect()
}

pub fn load_ranges(mem: &mut crate::memory::Memory, prefix: &str, ranges: &[(u32, u32)]) {
    for (a, b) in ranges {
        let path = format!("{}_{:08x}.bin", prefix, a);
        if let Ok(data) = fs::read(Path::new(&path)) {
            mem.load(&data, *a);
        }
    }
}
