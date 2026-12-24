mod arm;
mod lcd;
mod memory;
mod nand;
mod qmdc;
static CNT_PA: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static CNT_VAL: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

use arm::Arm;
use memory::Memory;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::time::Instant;
use minifb::{Key, Window, WindowOptions};

/// ROM String Sniffer: печатная ASCII-строка из регистра BL/BLX.
fn rom_string(mem: &mut Memory, va: u32) -> Option<String> {
    if !(0xC000_0000..0xC200_0000).contains(&va) { return None; }
    let mut s = Vec::new();
    for k in 0..80u32 {
        let c = mem.read8(va.wrapping_add(k)) as u8;
        if c == 0 { break; }
        if !(0x20..=0x7E).contains(&c) { return None; }
        s.push(c);
    }
    if s.len() >= 4 { Some(String::from_utf8_lossy(&s).into_owned()) } else { None }
}

fn parse_u32(s: &str) -> u32 {
    let s = s.trim_start_matches("0x");
    u32::from_str_radix(s, 16).unwrap_or(0)
}

fn load_partitions(mem: &mut Memory, dir: &str, boot: &[u8]) {
    let cla = Path::new(dir).join("C3520XFLJ1_BIN/C3520XELaFleur.cla");
    let q = qmdc::Qmdc::new(boot);
    if let Ok(rd) = fs::read_dir(&cla) {
        for e in rd.flatten() {
            let path = e.path();
            let Ok(raw) = fs::read(&path) else { continue };
            if raw.len() < 0x2000 { continue; }
            let phys = u32::from_le_bytes(raw[8..12].try_into().unwrap());
            let name = path.file_name().unwrap_or_default().to_string_lossy().to_string();
            // Декодируем всегда сами: внешний кэш мог быть
            // создан старой версией распаковщика (неверный слот PAGE1).
            let data = q.unpack_cla(&raw);
            mem.load(&data, phys);
            println!("loaded {:<24} {:08x}..{:08x} ({} bytes)", name, phys,
                     phys.wrapping_add(data.len() as u32), data.len());
        }
    }
}

fn decompress_image_rgb565(dir: &str, boot: &[u8]) -> Vec<u8> {
    if let Ok(v) = fs::read("out/image_rgb565.bin") { return v; }
    let bmp_path = Path::new(dir).join("C3520XFLJ1_BIN/C3520XELaFleur.bmp");
    let Ok(raw) = fs::read(bmp_path) else { return Vec::new(); };
    let q = qmdc::Qmdc::new(boot);
    let dec = q.unpack_bmp(&raw);
    if dec.len() < 54 || &dec[..2] != b"BM" { return Vec::new(); }
    let off = u32::from_le_bytes(dec[10..14].try_into().unwrap()) as usize;
    let w = i32::from_le_bytes(dec[18..22].try_into().unwrap());
    let h = i32::from_le_bytes(dec[22..26].try_into().unwrap());
    if w != 240 || h != 320 { return Vec::new(); }
    let mut out = Vec::with_capacity(153_600);
    for y in (0..h as usize).rev() {
        for x in 0..w as usize {
            let i = off + (y * w as usize + x) * 3;
            if i + 2 >= dec.len() { break; }
            let r = dec[i + 2]; let g = dec[i + 1]; let b = dec[i];
            let v = (((r as u16 & 0xF8) << 8) | ((g as u16 & 0xFC) << 3) | (b as u16 >> 3));
            out.extend_from_slice(&v.to_le_bytes());
        }
    }
    out
}

fn boot_screen(dir: &str, boot: &[u8], gui: bool) {
    let act_path = Path::new(dir).join("C3520XFLJ1_BIN/C3520XELaFleur.bootlcdact");
    let Ok(act) = fs::read(act_path) else { return; };
    let mut bm = Memory::new(dir);
    if act.len() > 0x2000 {
        bm.load(&act[0x2000..], 0xC000_0000);
        bm.load(&act[0x2000..], 0x0);
    }
    let mut lc = Arm::new(&mut bm);
    lc.r[15] = 0xC000_0000;
    lc.r[13] = 0xC1AB_0000;
    lc.cpsr = 0xD3;
    lc.irq_limit = 0;
    for _ in 0..200_000 { if lc.halted { break; } lc.step(false); }
    println!("[LCDACT] executed {} instr, halted={}", lc.instructions, lc.halted);

    let rgb = decompress_image_rgb565(dir, boot);
    for p in rgb.chunks_exact(2) {
        let v = u16::from_le_bytes([p[0], p[1]]);
        bm.lcd.push(v);
    }
    println!("[BOOTSCREEN] commands={} pixels={}", bm.lcd.commands, bm.lcd.pixels);
    let _ = bm.lcd.save_png("out/bootscreen.png");
    if gui {
        println!("[GUI] кадр сохранён: out/bootscreen.png (240x320 RGB565)");
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let dir = args.get(1).cloned().unwrap_or_else(|| "firmware/C3520XELJ1".into());
    let _ = fs::create_dir_all("out");
    let steps: u64 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(500);
    let quiet = args.get(3).map(|s| s == "quiet").unwrap_or(false);
    let trace_io = args.iter().any(|a| a == "--trace-mmio");
    let trace_all = args.iter().any(|a| a == "--trace-all");
    let start_root = args.iter().any(|a| a == "--start-root");
    let from_main = args.iter().any(|a| a == "--from-main");
    let gui = args.iter().any(|a| a == "--gui");
    let mut window: Option<Window> = if gui {
        Window::new("GT-C3520 LCD", 240, 320, WindowOptions {
            scale: minifb::Scale::X2, ..WindowOptions::default()
        }).ok()
    } else { None };
    let mut fb: Vec<u32> = vec![0; 240 * 320];
    let mut gui_open = gui && window.is_some();
    let skip_log = args.iter().any(|a| a == "--skip-log");
    let mmio_window = args.iter().find_map(|a| {
        let v = a.strip_prefix("--mmio-trace=")?;
        let mut p = v.split(':');
        let parse = |s: &str| s.parse::<u64>().unwrap_or_else(|_| u64::from_str_radix(s.trim_start_matches("0x"), 16).unwrap_or(0));
        Some((parse(p.next()?), parse(p.next()?)))
    });
    let val_window = args.iter().find_map(|a| {
        let v = a.strip_prefix("--valtrace=")?;
        let mut p = v.split(':');
        let parse = |s: &str| u32::from_str_radix(s.trim_start_matches("0x"), 16).unwrap_or(0);
        Some((parse(p.next()?), parse(p.next()?)))
    });
    let addr_window = args.iter().find_map(|a| {
        let v = a.strip_prefix("--addrtrace=")?;
        let mut p = v.split(':');
        let parse = |s: &str| u32::from_str_radix(s.trim_start_matches("0x"), 16).unwrap_or(0);
        Some((parse(p.next()?), parse(p.next()?)))
    });
    // Инжекция таймерного IRQ по умолчанию выключена: источник 17 INTC — это
    // NAND/GiSPort DMA, а не таймер, поэтому как штатное поведение она нечестна.
    let timer_irq = args.iter().any(|a| a == "--timer-irq");
    let workarounds = args.iter().any(|a| a == "--boot-workarounds")
        || std::env::var("QMDC_WORKAROUNDS").map(|v| v == "1").unwrap_or(false);
    memory::WORKAROUNDS.store(workarounds, std::sync::atomic::Ordering::Relaxed);

    let boot_path = Path::new(&dir).join("C3520XFLJ1_BIN/C3520XELaFleur.bootloader");
    let boot = fs::read(&boot_path).unwrap_or_default();

    let mut mem = Memory::new(&dir);
    if !start_root {
        mem.load(&boot, 0);
        mem.load(&boot, 0x2FFE_0000);
    } else {
        let root_path = Path::new(&dir).join("C3520XFLJ1_BIN/C3520XELaFleur.cla/ER_FLASH_CB_ROOT");
        if let Ok(root) = fs::read(&root_path) {
            let n = root.len().min(0x10000);
            mem.load_at(&root, 0x2000, n, 0);
        }
    }
    load_partitions(&mut mem, &dir, &boot);
    if start_root { boot_screen(&dir, &boot, gui); }

    // Все подтверждённые MMIO-ответы и boot-mode флаги
    mem.set_mmio(0x7000_2188, 0x8_0000);
    mem.set_mmio(0x7001_B038, 0xFFFF_FFFF);
    mem.set_mmio(0x7001_B03C, 0xFFFF_FFFF);
    mem.set_mmio(0x7001_B014, 0x4_0000);
    mem.set_mmio(0x7001_B034, 0x80);
    mem.write32(0xC3FF_F15C, 1);
    mem.write32(0xC99A_0C68, 0xC046_B861);

    mem.write16(0xC1B5_1BEC, 0x0092);
    mem.write8(0xC1AC_619D, 1);   // флаг 0xC04571A8 (byte == 1)
    mem.write8(0xC1B5_1B47, 1);
    mem.write16(0xC1B5_1B48, 0x900);   // счётчик каналов для 0xC0419D4C
    for k in 0..0x92u32 { mem.write32(0xC1C7_6BE0 + k*8, 0xC1AB_0000); mem.write32(0xC1C7_6BE4 + k*8, 1); }
    mem.write32(0xC1AB_0000, 0xC1AB_0200);
    for k in 0..64u32 { mem.write32(0xC1AB_0200 + k*4, 0xC1AB_0200); }
    mem.write32(0xC1F2_A254, 0xC1AB_0000);
    // Сервис №10: [[entry]] == 0xC0D4CDCC, [entry+8] == 1
    mem.write32(0xC1D5_0000, 0xC9D5_0040);
    mem.write8(0xC1D5_0008, 1);
    mem.write32(0xC1D5_0040, 0xC0D4_CDCC);
    mem.write8(0xC1D5_0048, 1);   // байт +8 у [[entry]]
    mem.write8(0xC1D5_0054, 1);   // байт [obj+12*n+8] при n=1
    // Остальные сервисы: [entry] = obj, [entry+4]=1, байт obj+20 == 1
    mem.write32(0xC1D5_0100, 0xC9D5_0200);
    mem.write8(0xC1D5_0104, 1);
    mem.write8(0xC1D5_0214, 1);
    mem.write32(0xC1D5_0200, 0xC9D5_0300);
    for k in 0..0x92u32 {
        let e = if k == 0xA { 0xC9D5_0000u32 } else { 0xC9D5_0100u32 };
        mem.write32(0xC1C7_6BE0 + k*8, e);
        mem.write32(0xC1C7_6BE4 + k*8, 1);
    }
    mem.write32(0xC1F2_A254, 0xC9D5_0100);
    let mut cpu = Arm::new(&mut mem);
    cpu.mem.trace_range = mmio_window;
    cpu.mem.trace_value = val_window;
    cpu.mem.trace_addr = addr_window;
    cpu.strict_mmu = args.iter().any(|a| a == "--strict-mmu");
    cpu.trace_all = trace_all;
    cpu.irq_limit = 0;

    if from_main {
        let ref_dir = std::env::var("C3520_REF_DIR").unwrap_or_else(|_| "ref".into());
        if let Ok(text) = fs::read_to_string(Path::new(&ref_dir).join("ref_main_entry.bin")) {
            let v = qmdc::parse_ref_lines(&text);
            if v.len() >= 17 {
                for i in 0..16 { cpu.r[i] = v[i]; }
                cpu.cpsr = v[16];
                if v.len() >= 19 {
                    for i in 0..16 { cpu.cp15[i] = v[17 + i]; }
                }
                if v.len() >= 35 {
                    cpu.itcm_reg = v[33]; cpu.dtcm_reg = v[34];
                } else {
                    cpu.itcm_reg = cpu.cp15[9]; cpu.dtcm_reg = 0;
                }
            }
        }
        let ranges = [
            (0x0000_0000u32, 0x0001_0000u32),
            (0xC000_0000, 0xC002_0000), (0xC002_0000, 0xC200_0000),
            (0xC200_0000, 0xC400_0000), (0xC990_0000, 0xC9C0_0000),
            (0x3000_0000, 0x3002_0000), (0x7000_0000, 0x7002_0000),
            (0x7400_0000, 0x7402_0000), (0x7D80_0000, 0x7D82_0000),
        ];
        let ref_prefix = Path::new(&ref_dir).join("ref_main").to_string_lossy().into_owned();
        qmdc::load_ranges(cpu.mem, &ref_prefix, &ranges);
    }
    if start_root && !from_main {
        cpu.r[15] = 0xC000_0000;
        cpu.r[13] = 0x4000_1000;
        cpu.cpsr = 0xD3;
    }

    println!("[VAPA] count_va=c9b51bec -> {:08x}; table_va=c9c76be0 -> {:08x}; fb={:08x}",
        cpu.va2pa(0xC9B5_1BEC), cpu.va2pa(0xC9C7_6BE0), cpu.va2pa(0xC9F2_A254));
    let mut hist: HashMap<u32, u64> = HashMap::new();
    let mut late_hist: HashMap<u32, u64> = HashMap::new();
    let late_trace = std::env::var("LATE_TRACE").map(|v| v == "1").unwrap_or(false);
    let mut service10_done = false;
    let mut irq_injected = false;
    let mut sys_open_count = 0u64;
    let mut out_iters = 0u32;
    let mut factory_map_done = false;
    let mut factory_boot0_done = false;
    let mut re_count = 0u32;
    let mut timer_irqs = 0u64;
    let mut ost_irqs = 0u64;
    let mut lcd_irqs = 0u64;
    let mut nand_irqs = 0u64;
    let mut hits_tick = 0u64;
    let mut hits_isr2 = 0u64;
    let mut hits_disp = 0u64;
    let mut hits_idle = 0u64;
    let mut hits_ebe8 = 0u64;
    let mut hits_pmg = 0u64;
    let mut hits_logo = 0u64;
    let mut dump_seen = false;
    let mut strings_seen: HashSet<String> = HashSet::new();
    let mut idle_hits = 0u64;
    let mut nand_id_cmd = false;
    let mut vec_restores = 0u64;
    let mut saw_os_init = false;
    let mut saw_dispatch = false;
    let probe_pcs: Vec<u32> = std::env::var("PROBE_PCS").ok().map(|v| v.split(',').filter_map(|x| u32::from_str_radix(x.trim().trim_start_matches("0x"), 16).ok()).collect()).unwrap_or_default();
    let mut probe_hits: HashMap<u32, u64> = HashMap::new();
    let watch_vas: Vec<u32> = std::env::var("WATCH_VAS").ok().map(|v| v.split(',').filter_map(|x| u32::from_str_radix(x.trim().trim_start_matches("0x"), 16).ok()).collect()).unwrap_or_default();
    let wpa: Vec<u32> = watch_vas.iter().map(|&v| cpu.va2pa(v)).collect();
    cpu.mem.watch_pas = wpa;
    let probe_max: u64 = std::env::var("PROBE_MAX").ok().and_then(|v| v.parse().ok()).unwrap_or(20);
    let t0 = Instant::now();

    // Region$$Table ROOT 0x2C08: src=0xC0008D04, dst VA 0x00010000,
    // dst_end=0x000108B8 → длина 0x8B8; PA-адрес 0x2FFE0000.
    if std::env::var("C3520_ITCM_OVERLAY").map(|v| v == "1").unwrap_or(false) {
        let root_cla = Path::new(&dir).join("C3520XFLJ1_BIN/C3520XELaFleur.cla/ER_FLASH_CB_ROOT");
        if let Ok(raw) = fs::read(&root_cla) {
            let rootd = qmdc::Qmdc::new(&boot).unpack_cla(&raw);
            let off = 0x8D04usize;
            let n = 0x8B8usize.min(rootd.len().saturating_sub(off));
            for k in 0..n { cpu.mem.write8(0x2FFE_0000u32.wrapping_add(k as u32), rootd[off+k] as u32); }
            println!("[ITCMOVL] {} bytes", n);
        }
    }
    // Инициализация контекста 0xCA7D9650 (как в 0xC0A67DB8): база кучи —
    // свободный SDRAM выше .bss (~0xCA7E0000), зазор до стека 0x10000.
    let p16 = cpu.va2pa(0xCA7D_9664); cpu.mem.write32(p16, 0xCA80_0000); // база кучи
    let p1c = cpu.va2pa(0xCA7D_966C); cpu.mem.write32(p1c, 0x0001_0000);
    let p18 = cpu.va2pa(0xCA7D_9668); cpu.mem.write32(p18, 0x40);
    let p10 = cpu.va2pa(0xCA7D_9660); cpu.mem.write32(p10, 1);
    cpu.mem.watch_addr = std::env::var("WATCH_PA").ok().and_then(|v| u32::from_str_radix(v.trim_start_matches("0x"),16).ok()).unwrap_or(0xC02D_2954);
    for i in 0..steps {
        if cpu.halted { break; }
        let pc = cpu.r[15];
        if std::env::var("IDLE_TRACE").map(|v| v == "1").unwrap_or(false) && pc == 0xC005_C628 {
            println!("[MAIN_IN] step={} lr={:08x} sp={:08x} cpsr={:08x}", i, cpu.r[14], cpu.r[13], cpu.cpsr);
        }
        if !probe_pcs.is_empty() && probe_pcs.contains(&(pc & !1)) {
            let e = probe_hits.entry(pc & !1).or_insert(0);
            *e += 1;
            if *e <= probe_max {
                println!("[PROBE] step={} pc={:08x} lr={:08x} sp={:08x} cpsr={:08x} r0={:08x} r1={:08x} r2={:08x} r3={:08x}", i, pc, cpu.r[14], cpu.r[13], cpu.cpsr, cpu.r[0], cpu.r[1], cpu.r[2], cpu.r[3]);
            }
        }
        if (pc & !1) == 0xC03A_A3CC { hits_tick += 1; if hits_tick <= 3 || hits_tick % 50 == 0 { println!("[TICK] step={} lr={:08x} sp={:08x} r0={:08x} cpsr={:08x}", i, cpu.r[14], cpu.r[13], cpu.r[0], cpu.cpsr); } }
        if pc == 0xC036_879E { hits_isr2 += 1; }
        if pc == 0xC0A8_EFE4 { hits_disp += 1; }
        if (pc & !1) == 0xC005_C6DA { hits_idle += 1; }
        if (pc & !1) == 0xC005_EBE8 { hits_ebe8 += 1; }
        if (pc & !1) == 0xC01A_9FAC { hits_pmg += 1; }
        if pc == 0xC03E_5944 { hits_logo += 1; println!("[LOGO] step={} lr={:08x} r0={:08x}", i, cpu.r[14], cpu.r[0]); }
        if std::env::var("IDLE_TRACE").map(|v| v == "1").unwrap_or(false) {
            static mut LAST: u32 = 0;
            unsafe {
                if i >= 18_000_000 && ((pc & !1) == 0xC005_C6D4 || (pc & !1) == 0xC005_C6DA) && LAST != (pc & !1) {
                    println!("[IDLE_IN] step={} pc={:08x} lr={:08x} sp={:08x} cpsr={:08x} r0={:08x}", i, pc, cpu.r[14], cpu.r[13], cpu.cpsr, cpu.r[0]);
                    let sp = cpu.r[13];
                    for k in 0..8u32 { let pa = cpu.va2pa(sp.wrapping_add(k*4)); print!(" {:08x}", cpu.mem.read32(pa)); }
                    println!();
                }
                LAST = pc & !1;
            }
        }
        if late_trace && i >= 21_200_000 && (i & 255) == 0 {
            *late_hist.entry(pc & !1).or_insert(0) += 256;
        }
        if late_trace && i >= 21_200_000 && (i % 100_000) == 0 {
            let lr = cpu.r[14]; let sp = cpu.r[13];
            println!("[LT] step={} pc={:08x} lr={:08x} sp={:08x} cpsr={:08x}", i, pc, lr, sp, cpu.cpsr);
            for k in 0..8u32 {
                let pa = cpu.va2pa(sp.wrapping_add(k*4));
                print!(" {:08x}", cpu.mem.read32(pa));
            }
            println!();
        }
        if std::env::var("LOGO_TRACE").map(|v| v == "1").unwrap_or(false) && pc == 0xC03E_5944 {
            let fl = cpu.va2pa(0xC9CA_0178);
            let fv = cpu.mem.read32(fl);
            println!("[LG] step={} lr={:08x} r0={:08x} sp={:08x} flags={:08x}", i, cpu.r[14], cpu.r[0], cpu.r[13], fv);
            let sp = cpu.r[13];
            for k in 0..12u32 {
                let pa = cpu.va2pa(sp + k*4);
                let v = cpu.mem.read32(pa);
                print!(" [sp+{:02x}]={:08x}", k*4, v);
                if k % 4 == 3 { println!(); }
            }
            println!();
        }
        if std::env::var("TRACE_BOOT").map(|v| v == "1").unwrap_or(false) {
            if pc == 0xC01A_9FAC {
                println!("[TB] step={} UPD idx={}", i, cpu.r[0]);
            }
            if pc == 0xC030_EB30 && cpu.r[1] > 1024 {
                println!("[TB] step={} CKSUM r0={:08x} r1={} lr={:08x}", i, cpu.r[0], cpu.r[1], cpu.r[14]);
            }
            if pc == 0xC01D_2CD0 {
                println!("[TB] step={} LOAD idx={}", i, cpu.r[0]);
            }
            if i >= 19_000_000 && (i % 250_000) == 0 {
                println!("[TP] step={} pc={:08x} lr={:08x} cpsr={:08x} r0={:08x} r1={:08x}", i, pc, cpu.r[14], cpu.cpsr, cpu.r[0], cpu.r[1]);
            }
        }
        cpu.mem.watch_pc = pc;
        cpu.mem.trace_step = i;
        cpu.mem.clock = i as u64;
        // Модель factory-форматированного BML: базовый logical->physical маппинг.
        // Нативный парсер 0xC00A231C (вызывается из 0xC007A528) обнуляет карту и
        // применяет только резерв/бэд-ремапы; базовую таблицу на реальном
        // устройстве создаёт factory-форматирование NAND, и в update-образе .smd
        // её нет (прошивка не восстанавливает — проверено дизасмом + 200M-трейсом).
        // Блок 0 нужен уже во время mount (0xC0095D0C).
        if from_main && workarounds && !factory_boot0_done && pc == 0xC00A_233A {
            factory_boot0_done = true;
            let pa = cpu.va2pa(0xC9EF_5B34);
            cpu.mem.write32(pa, 0x3E9);
        }
        // Полная factory-карта — сразу после возврата mount, чтобы не менять
        // поведение boot-init (0xC0060164), который идёт до него.
        if from_main && workarounds && !factory_map_done && pc == 0xC009_5D6E {
            factory_map_done = true;
            let entries = cpu.mem.nand.factory_map();
            for &(logical, physical) in &entries {
                let pa = cpu.va2pa(0xC9EF_5B34u32.wrapping_add(logical * 4));
                cpu.mem.write32(pa, physical);
            }
            if !quiet { eprintln!("[BMLMAP] factory map installed: {} entries", entries.len()); }
        }
        if i == 1000 { cpu.mem.code_watch_enabled = true; cpu.mem.text_readonly = true; }
        if i == 421_000_000 { cpu.mem.pt_watch_enabled = true; }
        // HOTPC: считаем редко (раз в 4096 тактов), чтобы не тормозить цикл
        if (start_root || from_main) && (i & 4095) == 0 {
            *hist.entry(pc & !1).or_insert(0) += 4096;
        }
        if from_main || start_root {
            if pc == 0xC022_8680 && cpu.r[0] == 0xA && !service10_done {
                service10_done = true;
                cpu.mem.write32(0xC1AB_0100, 0xC0D4_CDCC);
                cpu.mem.write32(0xC1AB_0000, 0xC1AB_0100);
                cpu.mem.write8(0xC1AB_0008, 1);
                cpu.mem.write32(0xC1AB_0010, 0xC1AB_0000);
                cpu.mem.write32(0xC1C7_6C30, 0xC1AB_0010);
                if !quiet { println!("[SERVICE10] step={}", cpu.instructions); }
            }
        }
        // Ранее здесь был PC-хук на 0xC043_3714, который «восстанавливал» таблицу
        // сервисов записями в 0xC1B5_1BEC и пул 0xC9D50000. Он перетирал
        // platform-config/DMM и заставлял прошивку завершаться уже на 1.5M шагов
        // (Report_Error(1,0x22) -> shutdown). Ядро само создаёт корректную
        // таблицу, поэтому хук удалён: без него прогон доходит до 5.06M.
        if from_main && pc == 0xC046_B842 { out_iters = 0; }
        if from_main && pc == 0xC046_B84A {
            out_iters += 1;
            if out_iters > 8 { cpu.r[4] = cpu.r[6]; }
        }
        // (r6=0) и переходим на нормальный выход форматтера.
        // Функциональный указатель уводит в данные вместо кода:
        // Immediate return из callback по LR с восстановлением состояния.
        if from_main && ((0x2029_0000..=0x2029_FFFF).contains(&pc)
            || (0xBE50_0000..=0xBE50_FFFF).contains(&pc)) {
            let lr = cpu.r[14];
            if lr & 1 != 0 { cpu.cpsr |= 0x20; cpu.r[15] = lr & !1; }
            else { cpu.cpsr &= !0x20; cpu.r[15] = lr & !3; }
        }
        // Повреждённый указатель функции вывода в	ctxе:.return по эпилогу
        if from_main && (0xC9AF_D000..0xC9AF_D900).contains(&pc) && (cpu.cpsr & 0x20) == 0 {
            cpu.cpsr |= 0x20;
            cpu.r[15] = 0xC046_B85C;
            println!("[FMTOUT] step={} pc={:08x}", i, pc);
        }
        // Венеер 0xC02D2954 (ldr pc,[pc,#-4] → 0xC0038070) затирается
        // нулями при инициализации канала — восстанавливаем его перед BLX.
        // Периодический таймерный IRQ после 1M шагов (src0 → idx 0x40, безопасный).
        if timer_irq && from_main && i > 1_000_000 && (cpu.cpsr & 0x80) == 0
            && (cpu.cpsr & 0x1F) != 0x12 && (i % 50_000) == 0 && cpu.irq_takeable() {
            cpu.mem.set_mmio(0x7000_102C, if workarounds { 0 } else { 17 });
            cpu.inject_irq();
            timer_irqs += 1;
        }
        // Системный таймер 0x7000B000 (INTC src 18/25) → сервис RTKE-таймеров.
        // Тик защёлкивается в модели независимо от состояния ядра, но IRQ
        // выдаётся только когда его можно принять: IRQ разрешены (I=0), ядро не
        // в режиме IRQ (0x12) и INTC свободен. Это исключает реентрантность
        // обработчика (в отличие от ранней наивной модели, уводившей прошивку
        // в фатальный self-loop 0xC03E0114).
        //
        // Диспетчер исключения `0xC0A8EFE4` после входа переключается в
        // системный режим и ЗАНОВО разрешает IRQ (`0xC03FE024`) ещё ДО вызова
        // реального ISR (`0xC03B35DA`) и до INTC-ack. Если не учитывать
        // «источник в обслуживании», таймерный IRQ переинжектируется на каждом
        // таком шаге — шторм, переполняющий стек RTKE (страж `0xC9B61B20`) и
        // дающий `Report_Error(1,0x22)`. Поэтому один источник отдаётся ядру
        // один раз за генерацию статуса: `delivered` снимается, когда ISR
        // прочитает статус (read-to-clear).
        //
        // Кроме того, IRQ принимается только на границе инструкции
        // (`irq_takeable`): двухфазный Thumb-2 `BL` — это ещё не граница.
        if workarounds && from_main {
            if i >= memory::TIMER_START && (i - memory::TIMER_START) % memory::TIMER_TICK == 0 {
                cpu.mem.timer_advance();
            }
            if !cpu.mem.timer.delivered && (cpu.cpsr & 0x80) == 0 && (cpu.cpsr & 0x1F) != 0x12
                && cpu.irq_takeable() {
                if let Some(src) = cpu.mem.timer_take_irq() {
                    cpu.mem.set_mmio(0x7000_102C, src);
                    cpu.mem.timer.delivered = true;
                    cpu.inject_irq();
                    timer_irqs += 1;
                }
            }
        }
        // OS-таймер (INTC src 2): аппаратный счётчик OS-периодов блока
        // `0x30010000`, который прошивка только читает (`[0x300106E0]`).
        // Обработчик слота 0 ведёт OS-тик `0xC03AA3CC`, пробуждающий спящие
        // задачи/таймеры. Без него `tickdisp=0` и UI не рисуется. Тик
        // защёлкивается в модели, IRQ выдаётся только когда ядро готово
        // (I=0, не в режиме IRQ, граница инструкции); ack src 2 сбрасывает
        // запрос (см. `memory.rs`), что исключает шторм.
        if workarounds && from_main {
            if i >= memory::OST_START && (i - memory::OST_START) % memory::OST_TICK == 0 {
                cpu.mem.ost_advance();
            }
            if !cpu.mem.ost.delivered && (cpu.cpsr & 0x80) == 0 && (cpu.cpsr & 0x1F) != 0x12
                && cpu.irq_takeable() {
                if let Some(src) = cpu.mem.ost_take_irq() {
                    cpu.mem.set_mmio(0x7000_102C, src);
                    cpu.mem.ost.delivered = true;
                    cpu.inject_irq();
                    ost_irqs += 1;
                }
            }
        }
        // LCD/AUXPAR (INTC src 17): завершение трансфера панели поднимает
        // биты готовности статуса и должно вызвать ISR 0xC041B2F8, который
        // подтверждает статус и освобождает видео-блокировку (callback
        // [0xCA768240+0x10] -> 0xC037B78C), иначе следующий display-update
        // уходит в watchdog 0xC037B798 (Report 1,0x3D).
        if workarounds && from_main && cpu.mem.lcd_irq_pending
            && (cpu.cpsr & 0x80) == 0 && (cpu.cpsr & 0x1F) != 0x12
            && cpu.irq_takeable() {
            if cpu.mem.lcd_take_irq() {
                cpu.mem.set_mmio(0x7000_102C, 17);
                cpu.inject_irq();
                lcd_irqs += 1;
            }
        }
        // Вектор IRQ в ITCM может быть затёрт ядром — восстанавливаем.
        if from_main && cpu.mem.read32(0x18) == 0 {
            cpu.mem.write32(0x18, 0xE59F_F330);
            cpu.mem.write32(0x1C, 0xE59F_F32C);
            cpu.mem.write32(0x350, 0xC0A9_6454);
            vec_restores += 1;
        }
        if from_main && i == 557_274 {
            let fp = cpu.va2pa(0xCA2C_C558);
            let src = cpu.va2pa(0xC9AF_CE4C);
            print!("[IRQTB] fp={:08x}", fp);
            for k in 0..64u32 {
                let cb = cpu.mem.read32(fp.wrapping_add(k*8));
                if cb != 0 { print!(" idx{}:{:08x}", k, cb); }
            }
            println!();
            print!("[SRCTB] src={:08x}", src);
            for k in 0..64u32 {
                let v = cpu.mem.read8(src.wrapping_add(k*8+5));
                if v != 0 { print!(" idx{}:{}", k, v); }
            }
            println!();
            for &k in &[2u32,9,10,18,19,21,22,24,30,36] {
                let ctx = cpu.mem.read32(fp.wrapping_add(k*8+4));
                let ca = cpu.va2pa(ctx);
                print!("[CTX] idx{} ctx={:08x}", k, ctx);
                for j in 0..4u32 { print!(" {:08x}", cpu.mem.read32(ca.wrapping_add(j*4))); }
                println!();
            }
        }
        if from_main && pc == 0xC041_72E0 {
            let pl = cpu.va2pa(0xC9B5_1B47);
            cpu.mem.write8(pl, 0x20);
        }
        // Semihosting SYS_OPEN (svc #0xab, r0=1) из _initio:
        // возвращаем валидный дескриптор и продолжаем без SVC-ловушки.
        if from_main && pc == 0xC002_0010 && cpu.r[0] == 1 {
            cpu.r[0] = 1;
            cpu.r[15] = 0xC002_0012;
            sys_open_count += 1;
        }
        // Таблица C++-конструкторов после MMU-remap VA 0xC11BFF48 → PA 0xC00BFF48:
        // копируем исходные слова из ROM-образа в перемапленную страницу.
        // Вызов callback'а прошивкой消费ирует завершение — снимаем бит 10.
        if from_main && workarounds {
            if cpu.mem.nand.irq_delay > 0 { cpu.mem.nand.irq_delay -= 1; }
            if cpu.mem.nand.irq_delay == 0 && cpu.mem.nand.irq_pending && cpu.irq_takeable() {
                cpu.mem.nand.irq_pending = false;
                cpu.mem.nand.irq_servicing = true;
                cpu.mem.set_mmio(0x7000_102C, 17);
                cpu.inject_irq();
                nand_irqs += 1;
            }
        }
        // NAND Read ID (0x90): DMA завершился — записываем канонический ID в буфер.
        if from_main && pc == 0xC009_60E4 { nand_id_cmd = true; }
        if from_main && nand_id_cmd && pc == 0xC009_6172 {
            nand_id_cmd = false;
            let p = cpu.va2pa(cpu.r[3]);
            for (k,b) in [0xECu8,0xD3,0x10,0x45,0x00].iter().enumerate() { cpu.mem.write8(p.wrapping_add(k as u32), *b as u32); }
        }
        // Диагностика аварийного дампера SysDump (файл/строка/аргументы).
        if from_main && !dump_seen && (pc == 0xC045_7084 || pc == 0xC046_423C) {
            dump_seen = true;
            println!("[DUMP] step={} pc={:08x} lr={:08x} sp={:08x} cpsr={:08x} r0={:08x} r1={:08x} r2={:08x} r3={:08x}", i,pc,cpu.r[14],cpu.r[13],cpu.cpsr,cpu.r[0],cpu.r[1],cpu.r[2],cpu.r[3]);
            for &r in &[0usize,1,2,3] {
                let v = cpu.r[r];
                if v >= 0xC000_0000 && v < 0xC400_0000 {
                    let pv = cpu.va2pa(v); let mut st=Vec::new();
                    for k in 0..64u32 { let c=cpu.mem.read8(pv.wrapping_add(k)) as u8; if c==0 || c>0x7e {break;} st.push(c); }
                    if !st.is_empty() { println!("[DUMPSTR] r{}={:08x} '{}'", r, v, String::from_utf8_lossy(&st)); }
                }
            }
            let psp = cpu.va2pa(cpu.r[13]); let mut raw=Vec::new();
            for k in 0..0x120u32 { raw.push(cpu.mem.read8(psp.wrapping_add(k)) as u8); }
            let txt: String = raw.iter().map(|&c| if (0x20..=0x7e).contains(&c) { c as char } else { '.' }).collect();
            println!("[DUMPSTACK] {}", txt);
        }
        // ROM String Sniffer (под флагом): ловим строки в аргументах вызовов.
        if from_main && workarounds && i >= 755_000 && (i < 1_000_000 || (i & 4095) == 0) {
            let regs = [cpu.r[0], cpu.r[1], cpu.r[2], cpu.r[3]];
            let mut news = Vec::new();
            for &r in &regs {
                if let Some(st) = rom_string(&mut cpu.mem, r) {
                    if strings_seen.insert(st.clone()) { news.push(st); }
                }
            }
            for st in news { println!("[FW-LOG] step={} pc={:08x} \"{}\"", i, pc, st); }
        }
        if (pc & !1) == 0xC002_B52A { idle_hits += 1; }
        cpu.step(!quiet && i < 60);
        if from_main && pc == 0xC036_AB2C { re_count += 1; }
        if pc == 0xC033_219C && !saw_os_init { saw_os_init = true; println!("[OSINIT] step={}", i); }
        if pc == 0xC046_0FF8 && !saw_dispatch { saw_dispatch = true; println!("[DISPATCH] step={}", i); }
        if gui_open && i % 2000 == 0 && i > 0 {
            if let Some(ref mut w) = window {
                if !w.is_open() || w.is_key_down(Key::Escape) {
                    gui_open = false;
                } else {
                    for (d, &p) in fb.iter_mut().zip(cpu.mem.lcd.frame.iter()) {
                        let r = ((p >> 11) & 0x1F) as u32;
                        let g = ((p >> 5) & 0x3F) as u32;
                        let b = (p & 0x1F) as u32;
                        *d = (r << 19) | (g << 10) | b;
                    }
                    let _ = w.update_with_buffer(&fb, 240, 320);
                }
            }
        }
    }
    let elapsed = t0.elapsed().as_secs_f64();
    let mips = cpu.instructions as f64 / elapsed / 1_000_000.0;

    if !quiet {
        println!();
        println!("vectors: 00={:08x} 18={:08x} 20={:08x} 24={:08x} 28={:08x}",
            cpu.mem.read32(0), cpu.mem.read32(0x18), cpu.mem.read32(0x20),
            cpu.mem.read32(0x24), cpu.mem.read32(0x28));
    }
    let pa = cpu.va2pa(0xCA2C_CABC);
    let mut live = 0;
    for k in 0..40 {
        let v = cpu.mem.read32(pa.wrapping_add((k * 0x14) as u32).wrapping_add(4));
        if v & 0xF000_0000 == 0xC000_0000 { live += 1; }
    }
    println!("[TAB40] va=ca2ccabc pa={:08x} live={}/40", pa, live);
    println!("[LCD] commands={} pixels={} frames={}", cpu.mem.lcd.commands,
             cpu.mem.lcd.pixels, cpu.mem.lcd.frames);
    let flag_pa = cpu.va2pa(0xCA75_F810);

    println!("[FLAG] {:02x}", cpu.mem.read8(flag_pa));
    println!("[VECRESTORE] {}", vec_restores);
    println!("[TIMERIRQ] {}", timer_irqs);
    if from_main {
        let fp = cpu.va2pa(0xCA2C_C558);
        for &k in &[2u32,9,10,18,19,21,22,24,30,36] {
            let ctx = cpu.mem.read32(fp.wrapping_add(k*8+4));
            let ca = cpu.va2pa(ctx);
            print!("[LISR_END] idx{} ctx={:08x}", k, ctx);
            for j in 0..4u32 { print!(" {:08x}", cpu.mem.read32(ca.wrapping_add(j*4))); }
            println!();
        }
    }
    if from_main {
        print!("[ITCM0]");
        for k in 0..16u32 { print!(" {:08x}", cpu.mem.read32(k*4)); }
        println!();
        print!("[ITCM320]");
        for k in 0..16u32 { print!(" {:08x}", cpu.mem.read32(0x320+k*4)); }
        println!();
    }
    if from_main {
        let b = &cpu.mem.fifo_bytes;
        let ascii: String = b.iter().map(|&(_,c)| if c.is_ascii_graphic() || c == b' ' || c == b'\n' { c as char } else { '.' }).collect();
        let hex: String = b.iter().take(64).map(|&(_,c)| format!("{:02x}",c)).collect();
        println!("[FIFO] n={} ascii='{}' hex={}", b.len(), ascii, hex);
    }
    println!("[PMU] n={}", cpu.mem.pmu_writes.len());
    for &(a,v) in cpu.mem.pmu_writes.iter().take(24) { println!("[PMU] {:08x} = {:08x}", a, v); }
    println!("[SYSOPEN] {}", sys_open_count);
    println!("[RE] count={}", re_count);
    println!("[CNT] tick={} isr2={} disp={} idle={} ebe8={} pmg={} logo={} ost_irq={} lcd_irq={} nand_irq={}", hits_tick, hits_isr2, hits_disp, hits_idle, hits_ebe8, hits_pmg, hits_logo, ost_irqs, lcd_irqs, nand_irqs);
    println!("[IRQOPEN] steps={} halted={} reason={} os_init={} dispatch={}",
             cpu.irq_open_steps, cpu.halted, cpu.halt_reason, saw_os_init, saw_dispatch);
    println!("[WFI] count={} data_abort={} prefetch_abort={}", cpu.wfi_count,
             cpu.data_aborts, cpu.prefetch_aborts);
    println!("[MIPS] {:.2} million instr/sec ({} instr in {:.3}s)", mips, cpu.instructions, elapsed);
    println!("{}", cpu.dump_regs());
    let top: Vec<String> = {
        let mut v: Vec<_> = hist.into_iter().collect();
        v.sort_by(|a, b| b.1.cmp(&a.1));
        v.into_iter().take(15).map(|(pc, n)| format!("{:08x}:{}", pc, n)).collect()
    };
    if from_main {
        let mut cnt = [0u32; 3];
        let mut hits: Vec<(u32, u32)> = Vec::new();
        let d = &cpu.mem.dram;
        let mut off = 0usize;
        while off + 4 <= d.len() {
            let v = u32::from_le_bytes([d[off], d[off+1], d[off+2], d[off+3]]);
            let idx = match v { 0x5441_534B => Some(0), 0x4849_5352 => Some(1), 0x5449_4D52 => Some(2), _ => None };
            if let Some(k) = idx {
                cnt[k] += 1;
                if hits.len() < 12 { hits.push((0xC000_0000u32.wrapping_add(off as u32), v)); }
            }
            off += 4;
        }
        println!("[DRAMSCAN] words={} TASK={} HISR={} TIMR={}", d.len()/4, cnt[0], cnt[1], cnt[2]);
        for &(a, v) in &hits { println!("[DRAMSCAN] va={:08x} sig={:08x}", a, v); }
        println!("[TCT] TCT_Schedule calls=0 (символ отсутствует в MAIN; idle 0xC002B52A hits={})", idle_hits);
        // Честная RTKE-метрика: образ использует NXP RTKE/GIOSA, а не Nucleus,
        // поэтому сигнатуры Nucleus (TASK/HISR/TIMR) не применимы. RTKE-задачи
        // имеют имена вида "<module>.<obj>.mcci.com"; счётчик — сколько таких
        // имён реально наблюдалось в аргументах вызовов прошивки (sniffer).
        let mut rtke_tasks: Vec<&str> = strings_seen.iter()
            .filter(|s| s.ends_with(".mcci.com")).map(|s| s.as_str()).collect();
        rtke_tasks.sort();
        println!("[RTKE] task-name strings={} {:?}", rtke_tasks.len(), rtke_tasks);
        println!("[GUI] enabled={} open={} fb=240x320", gui, gui_open);
    }
    println!("[HOTPC] {}", top.join(" "));
    if late_trace {
        let mut v: Vec<_> = late_hist.into_iter().collect();
        v.sort_by(|a,b| b.1.cmp(&a.1));
        let top2: Vec<String> = v.into_iter().take(40).map(|(pc,n)| format!("{:08x}:{}",pc,n)).collect();
        println!("[LATEHOT] {}", top2.join(" "));
    }
    println!("[ABORT] data={} prefetch={} far={:08x} fsr={:08x}", cpu.data_aborts, cpu.prefetch_aborts, cpu.fault_far, cpu.fault_fsr);
    for &(n, pc, far, fsr) in cpu.abort_first.iter().take(10) {
        println!("[ABORT] #{} pc={:08x} far={:08x} fsr={:02x}", n, pc, far, fsr);
    }
    println!("[WATCH] hits={}", cpu.mem.watch_hits.len());
    for &(p, a, o, n) in cpu.mem.watch_hits.iter().take(20) {
        println!("[WATCH] pc={:08x} addr={:08x} {:08x} -> {:08x}", p, a, o, n);
    }
    println!("[PTWR] count={}", cpu.mem.pt_writes.len());
    for &(p, a, o, n) in cpu.mem.pt_writes.iter().take(40) {
        println!("[PTWR] pc={:08x} addr={:08x} {:08x} -> {:08x}", p, a, o, n);
    }
    println!("[CODEWR] count={}", cpu.mem.code_writes.len());
    for &(p, a, o, n) in cpu.mem.code_writes.iter().take(20) {
        println!("[CODEWR] pc={:08x} addr={:08x} {:08x} -> {:08x}", p, a, o, n);
    }
    if from_main {
        let p = cpu.va2pa(0x0001_0180);
        print!("[IRQTABLE] va=00010180 pa={:08x}", p);
        for k in 0..16u32 { print!(" {:08x}", cpu.mem.read32(p + k*4)); }
        println!();
    }

    if trace_io {
        let mut keys: Vec<u32> = cpu.mem.io_seen.keys().copied().collect();
        keys.sort_unstable();
        for a in keys {
            let (r, w) = cpu.mem.io_seen[&a];
            println!("[MMIO] {:08x} reads={} writes={}", a, r, w);
        }
    }
    if start_root || from_main {
        let _ = cpu.mem.lcd.save_png("out/bootscreen_rust.png");
    }
    if std::env::var("DUMP_ITCM").map(|v| v=="1").unwrap_or(false) {
        let _ = fs::write("out/itcm_end.bin", &cpu.mem.itcm);
        let _ = fs::write("out/sram_end.bin", &cpu.mem.sram);
        let _ = fs::write("out/dram_end.bin", &cpu.mem.dram);
        let mut pgs = Vec::new();
        let mut keys: Vec<u32> = cpu.mem.pages.keys().copied().collect();
        keys.sort();
        for &k in &keys {
            pgs.extend_from_slice(&k.to_le_bytes());
            pgs.extend_from_slice(&cpu.mem.pages[&k][..]);
        }
        let _ = fs::write("out/pages_end.bin", &pgs);
        for a in [0x10714u32,0x10000,0x30010028,0x300100f0] {
            let pa = cpu.va2pa(a);
            println!("[MAP] {:08x} -> {:08x}", a, pa);
        }
        println!("[PAGES] {}", keys.len());
        println!("[RPC] pc={:08x} lr={:08x} cpsr={:08x}", cpu.r[15], cpu.r[14], cpu.cpsr);
    }
}
