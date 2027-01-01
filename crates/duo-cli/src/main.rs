//! duoscreen-cli: diagnostics for DuoScreen (not needed for normal use; the app is DuoScreen.exe).
//!
//!   duoscreen-cli list                 monitors, GPUs, which monitor would be shared
//!   duoscreen-cli caps [--sw]          encoders / decoders this PC can use (incl. "Keskin Yazı")
//!   duoscreen-cli loopback [options]   sender + receiver in one process over 127.0.0.1, with injected loss
//!   duoscreen-cli display plan [WxH@Hz]   what "Genişlet" would do (read only: nothing is changed)
//!   duoscreen-cli display attach [WxH@Hz] / detach   does it (changes the display setup: for a supervised test)
//!   duoscreen-cli display add-mode WxH@Hz   the driver offers that mode (its settings + device restart, UAC)
//!   duoscreen-cli input selftest       touch / pen: what this PC can play and has; makes the synthetic pen, plays one
//!                                      hover-only move where the mouse pointer is (no touch, no click), removes it
mod loopback;

use anyhow::{bail, Result};
use duo_media::{caps, gfx, monitors, vdisplay};

fn main() {
    if let Err(e) = run() {
        eprintln!("hata: {e:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    duo_media::init()?;
    duo_media::set_dpi_aware();
    duo_media::crashlog::install(None);
    match args.first().map(|s| s.as_str()) {
        Some("list") => list(),
        Some("caps") => caps_cmd(args.iter().any(|a| a == "--sw")),
        Some("loopback") => loopback::run(&args[1..]),
        Some("display") => display(&args[1..]),
        Some("input") => input_cmd(&args[1..]),
        _ => {
            println!("kullanım: duoscreen-cli list | caps [--sw] | display plan|attach|detach|add-mode [WxH@Hz] | input selftest | loopback [--seconds N] [--loss P] [--burst N] [--feedback-loss P] [--jitter MS] [--fec auto|off|low|medium|high] [--mbps N] [--fps N] [--size WxH] [--codec auto|h264|hevc444] [--sw] [--sw-enc] [--audio] [--size-steps 2:1,4:2,6:0] [--present-png dosya.png] [--json]");
            Ok(())
        }
    }
}

/// `input selftest`: the synthetic pen, made and removed again (one hover-only move where the pointer already is).
fn input_cmd(args: &[String]) -> Result<()> {
    let yes = |b: bool| if b { "var" } else { "yok" };
    match args.first().map(|s| s.as_str()) {
        Some("selftest") => {
            let (touch, pen) = duo_media::input::can_inject();
            let (has_touch, has_pen) = duo_media::input::digitizers();
            println!("Oynatabilir (gönderici olarak): dokunmatik {}, kalem {}", yes(touch), yes(pen));
            println!("Ekranında (alıcı olarak): dokunmatik {}, kalem {}", yes(has_touch), yes(has_pen));
            match duo_media::input::pen_selftest() {
                Ok(m) => {
                    println!("Kalem denemesi: {m}");
                    Ok(())
                }
                Err(e) => bail!("kalem denemesi başarısız: {e}"),
            }
        }
        _ => {
            println!("kullanım: duoscreen-cli input selftest   (kalem cihazı oluşturur, fare işaretçisinin olduğu yerde havada bir hareket oynatır, kalemi kaldırır ve cihazı siler; dokunma ya da tıklama yoktur)");
            Ok(())
        }
    }
}

fn list() -> Result<()> {
    println!("Ekran kartları:");
    for a in gfx::list_adapters()? {
        println!(
            "  [{}] {} ({}, {} MB{})",
            a.index,
            a.name,
            gfx::vendor_name(a.vendor),
            a.vram_mb,
            if a.software { ", yazılım" } else { "" }
        );
    }
    let mons = monitors::list_monitors();
    println!("Ekranlar:");
    for m in &mons {
        println!(
            "  {}{}{} {}x{} @{} Hz, konum ({},{}), kart {} çıkış {}\n      kimlik: {}",
            m.name,
            if m.virtual_display { " [sanal]" } else { "" },
            if m.primary { " [birincil]" } else { "" },
            m.width,
            m.height,
            m.hz,
            m.x,
            m.y,
            m.adapter_index,
            m.output_index,
            m.id
        );
    }
    // the same read-only look as the app's "Sanal Ekran" card (nothing is changed)
    let vd = monitors::virtual_display(&mons);
    let state = match vd.state {
        monitors::VirtualState::On => "açık",
        monitors::VirtualState::Off => "kapalı (ana ekran yansıtılır)",
        monitors::VirtualState::None => "sürücü yok",
    };
    println!("Sanal ekran: {state}; sürücü: {}; ekran: {}", or_dash(&vd.driver), or_dash(&vd.monitor));
    match monitors::pick_capture(&mons, "") {
        Some(m) => println!("Otomatik seçimde paylaşılacak ekran: {}", m.name),
        None => bail!("masaüstüne bağlı ekran yok"),
    }
    Ok(())
}

/// "2880x1620@60" (the receiver's screen); default 1920x1080@60.
fn parse_mode(s: Option<&String>) -> Result<vdisplay::Mode> {
    let Some(s) = s else { return Ok(vdisplay::Mode::new(1920, 1080, 60)) };
    let (size, hz) = s.split_once('@').unwrap_or((s, "60"));
    let (w, h) = size.split_once(['x', 'X']).ok_or_else(|| anyhow::anyhow!("biçim: 2880x1620@60"))?;
    Ok(vdisplay::Mode::new(w.trim().parse()?, h.trim().parse()?, hz.trim().parse()?))
}

fn display(args: &[String]) -> Result<()> {
    use vdisplay::*;
    let want = parse_mode(args.get(1))?;
    let dir = duo_core::config::app_dir();
    match args.first().map(|s| s.as_str()) {
        Some("plan") => {
            let t = query()?;
            println!("Etkin yollar:");
            for p in t.paths.iter().filter(|p| p.active) {
                let r = p.rect.unwrap_or_default();
                println!(
                    "  {}{} {}x{} @{} Hz, konum ({},{}), kaynak {} hedef {} ({})",
                    or_dash(&p.monitor_name),
                    if p.virtual_target { " [sanal]" } else { "" },
                    r.w,
                    r.h,
                    p.hz,
                    r.x,
                    r.y,
                    p.source_id,
                    p.target_id,
                    p.gdi_name
                );
            }
            let memo = duo_engine::extend::Memo::load(&dir.join(duo_engine::extend::FILE));
            println!("İşaret dosyası: DuoScreen açtı = {}, hatırlanan konum = {:?}", memo.attached_by_app, memo.position);
            println!("Alıcının ekranı (istenen): {}x{} @{} Hz", want.width, want.height, want.hz);
            match find_driver_device() {
                Some(d) => {
                    let file = driver_settings_file(d.kind);
                    let text = file.as_ref().and_then(|f| std::fs::read(f).ok()).map(|b| String::from_utf8_lossy(&b).into_owned());
                    let change = text.as_deref().map(|t| driver_file_change(d.kind, t, want).is_some());
                    println!(
                        "Sürücü: {} ({}, {:?}); ayar dosyası {}: {}",
                        d.instance_id,
                        d.hardware_id,
                        d.kind,
                        file.map(|f| f.display().to_string()).unwrap_or_else(|| "-".into()),
                        match change {
                            Some(true) => "bu kip yok; \"Çözünürlüğü Ekle\" bir satır ekler ve aygıtı yeniden başlatır (tek UAC)",
                            Some(false) => "bu kip zaten var",
                            None => "okunamadı",
                        }
                    );
                }
                None => println!("Sürücü: bulunamadı"),
            }
            match find_virtual(&t) {
                VirtualTarget::Missing => println!("Sanal ekran yok: Genişlet çalışamaz (sürücü ya da ekranı yok)."),
                VirtualTarget::Active(i) => {
                    let p = &t.paths[i];
                    let r = p.rect.unwrap_or_default();
                    println!("Sanal ekran zaten açık: {} {}x{} konum ({},{}).", p.monitor_name, r.w, r.h, r.x, r.y);
                    println!("Genişlet onu olduğu gibi kullanır; DuoScreen açmadıysa oturum sonunda kapatmaz.");
                    let offered = source_modes(&p.gdi_name);
                    println!("Sunulan kipler: {}", offered.iter().map(|m| format!("{}x{}@{}", m.width, m.height, m.hz)).collect::<Vec<_>>().join(", "));
                }
                VirtualTarget::Inactive(i) => {
                    let p = &t.paths[i];
                    println!("Sanal ekran kapalı: {} ({})", p.monitor_name, p.monitor_path);
                    println!("1) Açılacak yol: kaynak {} ({}) -> hedef {}, kipi Windows seçer", p.source_id, or_dash(&p.gdi_name), p.target_id);
                    let plan = plan_attach(&t, i);
                    println!(
                        "   SetDisplayConfig'e verilecek: {} yol ({} etkin yol aynen + sanal), {} kip; SDC_APPLY|USE_SUPPLIED|ALLOW_CHANGES|SAVE_TO_DATABASE",
                        plan.paths.len(),
                        plan.paths.len() - 1,
                        plan.modes.len()
                    );
                    // the modes are known once it is on; an inactive source may list some already
                    let offered = source_modes(&p.gdi_name);
                    let mode = choose_mode(&offered, want);
                    if offered.is_empty() {
                        println!("2) Kip: sanal ekran kapalıyken sunduğu kipler okunamıyor; açılınca {}x{}@{} Hz'e en yakını seçilir", want.width, want.height, want.hz);
                    } else {
                        println!("   Sunulan kipler (kapalıyken okunan): {}", offered.iter().map(|m| format!("{}x{}@{}", m.width, m.height, m.hz)).collect::<Vec<_>>().join(", "));
                    }
                    let m = mode.unwrap_or(want);
                    let others = t.desktop();
                    let pos = place(&others, (m.width, m.height), memo.position, memo.side.unwrap_or(Side::Right));
                    println!("2) Kip: {}x{} @{} Hz, konum ({},{}) (birincil ekranın sağı ya da kullanıcının son yeri)", m.width, m.height, m.hz, pos.0, pos.1);
                    println!("Diğer ekranlara ve birincil seçimine dokunulmaz. Hiçbir şey değiştirilmedi.");
                }
            }
            Ok(())
        }
        Some("attach") => {
            let x = duo_engine::extend::Extend::new(std::sync::Arc::new(Win32Display), std::sync::Arc::new(OfferedModesOnly), &dir);
            let p = x.prepare(Some(want)).map_err(|e| anyhow::anyhow!(e))?;
            println!("Açık: {} {}x{} @{} Hz (DuoScreen açtı: {})", p.monitor, p.mode.width, p.mode.height, p.mode.hz, p.attached_by_app);
            Ok(())
        }
        Some("add-mode") => {
            // the driver's settings file + a device restart (one UAC prompt): for the supervised test only
            let done = VddDriver.ensure_mode(want)?;
            println!("Sürücü {}x{} @{} Hz sunuyor: {done}", want.width, want.height, want.hz);
            Ok(())
        }
        Some("detach") => {
            let x = duo_engine::extend::Extend::new(std::sync::Arc::new(Win32Display), std::sync::Arc::new(OfferedModesOnly), &dir);
            x.release_now();
            println!("Kapatıldı (yalnızca DuoScreen açtıysa).");
            Ok(())
        }
        _ => bail!("kullanım: duoscreen-cli display plan|attach|detach|add-mode [WxH@Hz]"),
    }
}

fn or_dash(s: &str) -> &str {
    if s.is_empty() {
        "-"
    } else {
        s
    }
}

fn caps_cmd(sw: bool) -> Result<()> {
    let g = gfx::Gfx::best().ok();
    println!("Ekran kartı: {}", caps::gpu_label(g.as_ref()));
    if let Some(g) = &g {
        println!("Kodlayıcılar (gönderici):");
        let e = caps::encoders(g);
        if e.is_empty() {
            println!("  yok");
        }
        for c in &e {
            println!("  {} — {}", c.codec.label(), c.name);
        }
        let p = duo_media::decode::gpu_profiles(g);
        println!("GPU çözme profilleri: {}", p.len());
        println!(
            "  HEVC 4:4:4 profili (DXVA Main444): {}",
            if p.contains(&duo_media::decode::DXVA_HEVC_MAIN444) { "var" } else { "yok" }
        );
    }
    println!("Çözücüler (alıcı{}):", if sw { ", yazılım zorlandı" } else { "" });
    let dec = caps::decoders(g.as_ref(), sw);
    for c in &dec {
        println!("  {} — {}", c.codec.label(), c.name);
    }
    if let (Some(g), false) = (&g, dec.iter().any(|d| d.codec == duo_core::proto::Codec::Hevc444)) {
        // why "Keskin Yazı" cannot be shown here
        match duo_media::decode::Decoder::new(Some(g), duo_core::proto::Codec::Hevc444, 1920, 1080, 60, false) {
            Ok(d) => println!("  HEVC 4:4:4 çözücü açıldı ({}), tam renk çıkışı: {}", d.name, if d.full_chroma() { "evet" } else { "henüz bilinmiyor" }),
            Err(e) => println!("  HEVC 4:4:4 yok: {e:#}"),
        }
    }
    Ok(())
}
