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
            if slot.len() < 0x14 {
                out.extend_from_slice(slot);
                return;
            }
            let a = u32::from_le_bytes(slot[4..8].try_into().unwrap()) as usize;
            let b = u32::from_le_bytes(slot[8..12].try_into().unwrap()) as usize;
            let c = u32::from_le_bytes(slot[12..16].try_into().unwrap()) as usize;
            let d = u32::from_le_bytes(slot[16..20].try_into().unwrap()) as usize;
            let pay = &slot[0x14..0x14usize.saturating_add(a).min(slot.len())];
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

#[cfg(test)]
mod tests {
    use super::*;

    fn literal_block() -> Vec<u8> {
        (0u8..16).collect()
    }

    #[test]
    fn cbit_reads_msb_first_and_zero_pads_past_end() {
        let mut bits = CBit::new(&[0b1010_0101]);
        let got: Vec<u32> = (0..9).map(|_| bits.bit()).collect();
        assert_eq!(got, vec![1, 0, 1, 0, 0, 1, 0, 1, 0]);
    }

    #[test]
    fn stream_reads_bytes_u16_and_raw_and_rejects_truncated_input() {
        let mut s = Stream::new(&[0xAB, 0x34, 0x12, 0xCD]);
        assert_eq!(s.byte(), Ok(0xAB));
        assert_eq!(s.u16le(), Ok(0x1234));
        assert_eq!(s.raw16(1), Ok(vec![0xCD]));
        assert_eq!(s.byte(), Err(()));
        assert_eq!(s.u16le(), Err(()));
        assert_eq!(s.raw16(1), Err(()));

        let mut short = Stream::new(&[0x34]);
        assert_eq!(short.u16le(), Err(()));
        assert_eq!(short.raw16(2), Err(()));
    }

    #[test]
    fn decode_copies_initial_literals_then_raw_16_byte_group() {
        let q = Qmdc::new(&[]);
        // C bits: 0,0 -> copy the next 16 literal bytes.
        // D is unused. Literals are bytes 0x00..0x20. Output size B is 32.
        let c = [0x00];
        let literals: Vec<u8> = (0u8..32).collect();
        let out = q.decode(&c, &[], &literals, 32).unwrap();
        assert_eq!(out, literals);

        // Same input with B = 20 must truncate the 32-byte expansion.
        let out = q.decode(&c, &[], &literals, 20).unwrap();
        assert_eq!(out, literals[..20]);
    }

    #[test]
    fn decode_copies_domain_word_for_short_block() {
        let q = Qmdc::new(&[]);
        // C bits: 1 (short-block group), 1 (keep distance = 1).
        // D byte 0x80 = flags: first short block copies the domain word.
        // The domain word at output[14..16] is 0x0E0F -> bytes [14, 15].
        let lit = literal_block();
        let out = q.decode(&[0xC0], &[0x80], &lit, 18).unwrap();
        let mut expected = lit;
        expected.extend_from_slice(&[14, 15]);
        assert_eq!(out, expected);
    }

    #[test]
    fn decode_xors_domain_word_with_global_table_entry() {
        let mut boot = vec![0u8; 0x9AB0 + 512];
        boot[0x9AB0 + 2 * 2] = 0x34;
        boot[0x9AB0 + 2 * 2 + 1] = 0x12; // global[2] = 0x1234
        let q = Qmdc::new(&boot);
        // C bits: 1 (short-block group), 1 (keep distance), 0 (global table path).
        // D bytes: 0x00 flags (no domain copy), 0x02 global table index.
        // Domain word 0x0F0E XOR global[2] 0x1234 = 0x1D3A -> bytes [0x3A, 0x1D].
        let lit = literal_block();
        let out = q.decode(&[0xC0], &[0x00, 0x02], &lit, 18).unwrap();
        let mut expected = lit;
        expected.extend_from_slice(&[0x3A, 0x1D]);
        assert_eq!(out, expected);
    }

    #[test]
    fn decode_rejects_truncated_literal_stream() {
        let q = Qmdc::new(&[]);
        assert_eq!(q.decode(&[], &[], &[0u8; 15], 16), Err(()));
        // First 16 literals exist, but the requested raw 16-byte group is missing.
        assert_eq!(q.decode(&[0x00], &[], &[0u8; 16], 32), Err(()));
    }

    #[test]
    fn unpack_slot_handles_truncated_qmdc_and_qmdu() {
        let q = Qmdc::new(&[]);
        let mut out = Vec::new();
        let truncated = b"QMDC\x01\x02\x03\x04\x05\x06\x07\x08";
        q.unpack_slot(truncated, &mut out);
        assert_eq!(out, truncated);

        out.clear();
        q.unpack_slot(b"QMDU\x04\x00\x00\x00ABCD", &mut out);
        assert_eq!(out, b"ABCD");

        // QMDU claims 8 bytes, but only 2 are present: copy what exists.
        out.clear();
        q.unpack_slot(b"QMDU\x08\x00\x00\x00AB", &mut out);
        assert_eq!(out, b"AB");
    }

    #[test]
    fn unpack_slot_decodes_minimal_synthetic_qmdc_record() {
        let q = Qmdc::new(&[]);
        let lit = literal_block();
        let record_len = 0x14 + 16 + 1;
        let mut slot = Vec::new();
        slot.extend_from_slice(b"QMDC");
        slot.extend_from_slice(&(record_len as u32).to_le_bytes()); // A
        slot.extend_from_slice(&18u32.to_le_bytes()); // B = 18 output bytes
        slot.extend_from_slice(&1u32.to_le_bytes()); // C = 1 bit-stream byte
        slot.extend_from_slice(&1u32.to_le_bytes()); // D = 1 flags byte
        slot.extend_from_slice(&[0xC0]); // C stream: group=1, keep distance
        slot.extend_from_slice(&[0x80]); // D stream: copy domain word
        slot.extend_from_slice(&lit);
        let mut out = Vec::new();
        q.unpack_slot(&slot, &mut out);
        let mut expected = lit;
        expected.extend_from_slice(&[14, 15]);
        assert_eq!(out, expected);
    }

    #[test]
    fn unpack_cla_returns_short_blobs_and_empty_payload() {
        let q = Qmdc::new(&[]);
        let short = vec![0xAA; 0x1FFF];
        assert_eq!(q.unpack_cla(&short), short);

        let empty = vec![0u8; 0x2000]; // payload size = 0
        assert_eq!(q.unpack_cla(&empty), Vec::<u8>::new());
    }
}
