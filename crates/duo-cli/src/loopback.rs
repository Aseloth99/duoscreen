//! `duoscreen-cli loopback`: the whole pipeline on this PC over 127.0.0.1 (nothing is shown on the screen).
use anyhow::{bail, Result};
use duo_core::config::{CodecPref, FecPref};
use duo_engine::loopback::{self, LoopbackConfig};

pub fn run(args: &[String]) -> Result<()> {
    let mut c = LoopbackConfig::default();
    let mut json = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = || it.next().cloned().unwrap_or_default();
        match a.as_str() {
            "--seconds" => c.seconds = val().parse()?,
            "--loss" => c.loss = val().parse::<f64>()? / 100.0,
            "--burst" => {
                // bursts of about N packets, ~0.2 % of packets start one
                c.burst_len = val().parse()?;
                c.burst_prob = 0.002;
            }
            "--feedback-loss" => c.feedback_loss = val().parse::<f64>()? / 100.0,
            "--jitter" => c.jitter_ms = val().parse::<f64>()?,
            "--fec" => {
                c.fec = match val().as_str() {
                    "off" => FecPref::Off,
                    "low" => FecPref::Low,
                    "medium" => FecPref::Medium,
                    "high" => FecPref::High,
                    _ => FecPref::Auto,
                }
            }
            "--mbps" => c.max_mbps = val().parse()?,
            "--fps" => c.fps = val().parse()?,
            "--size" => {
                let v = val();
                let Some((w, h)) = v.split_once('x') else { bail!("--size 1920x1080 biçiminde olmalı") };
                c.width = w.parse()?;
                c.height = h.parse()?;
            }
            "--codec" => {
                c.codec = match val().as_str() {
                    "hevc444" => CodecPref::Sharp,
                    "h264" => CodecPref::H264,
                    _ => CodecPref::Auto,
                }
            }
            "--sw" => c.software_decode = true,
            // Microsoft's software H.264 encoder on the sender ("Yazılımla Kodla")
            "--sw-enc" => c.software_encode = true,
            // a sine as the sender's sound; the receiver keeps it in memory (nothing is captured or played)
            "--audio" => c.audio = true,
            // "2:1,4:2,6:0": at 2 s step 1 of the ladder, at 4 s step 2, at 6 s the full size again (as a bad link
            // would lower the size and room would bring it back)
            "--size-steps" => {
                for part in val().split(',').filter(|p| !p.trim().is_empty()) {
                    let Some((t, step)) = part.split_once(':') else { bail!("--size-steps 2:1,4:2,6:0 biçiminde olmalı") };
                    c.size_steps.push((t.trim().parse()?, step.trim().parse()?));
                }
            }
            "--present-png" => c.snapshot = Some(val()),
            "--json" => json = true,
            other => bail!("bilinmeyen seçenek: {other}"),
        }
    }
    eprintln!(
        "Döngü denemesi: {}x{} @{} fps, en çok {} Mbps, kayıp %{:.1}{}{}, {:.0} s ...",
        c.width,
        c.height,
        c.fps,
        c.max_mbps,
        c.loss * 100.0,
        if c.burst_prob > 0.0 { format!(" + ~{:.0} paketlik patlamalar", c.burst_len) } else { String::new() },
        if c.jitter_ms > 0.0 { format!(", 0-{:.0} ms gecikme oynaması", c.jitter_ms) } else { String::new() },
        c.seconds
    );
    let r = loopback::run(&c)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&r)?);
        return Ok(());
    }
    println!("Kodek            {} ({} -> {}), {}x{}", r.codec, r.encoder, r.decoder, r.width, r.height);
    println!("Süre             {:.1} s, gösterilen kare {} (ort. {:.1} fps)", r.seconds, r.frames_presented, r.fps_avg);
    println!(
        "Gecikme          ort. {:.1} ms, p50 <= {:.0} ms, p95 <= {:.0} ms, p99 <= {:.0} ms (yakalama -> ekrana çizim)",
        r.latency_avg_ms, r.latency_p50_ms, r.latency_p95_ms, r.latency_p99_ms
    );
    println!("En uzun boşluk   {:.0} ms, 100 ms üstü donma: {}", r.max_gap_ms, r.freezes);
    println!(
        "Kayıp            hatta %{:.2} ({} paket düşürüldü / {} geldi)",
        r.wire_loss_pct, r.packets_dropped_by_test, r.packets_received
    );
    println!(
        "Onarım           FEC ile {} kare, yeniden gönderimle {} kare; onarılamayan {} kare, atlanan {}",
        r.frames_repaired_fec, r.frames_repaired_retx, r.frames_lost, r.frames_skipped
    );
    println!("Anahtar kare     {} (istek {}), çözme hatası {}{}", r.keyframes, r.key_requests, r.decode_errors, if r.software_fallback { ", yazılıma geçildi" } else { "" });
    println!("Bit hızı         ort. {:.1} Mbps, RTT ort. {:.2} ms, FEC ort. %{:.0}", r.bitrate_avg_mbps, r.rtt_avg_ms, r.fec_pct_avg);
    if !r.sizes_seen.is_empty() && (r.sizes_seen.len() > 1 || r.resizes > 0) {
        let steps: Vec<String> = r.sizes_seen.iter().map(|s| format!("{:.1} s {}x{} ({} kare)", s.0, s.1, s.2, s.3)).collect();
        println!("Boyut            {} değişiklik: {}", r.resizes, steps.join(" -> "));
    }
    if c.audio {
        println!(
            "Ses              gönderilen {} kare, gelen {}, çalınan {}, uydurulan {}, kopyayla kurtarılan {}; {:.1} Hz, RMS {:.3}, duyulan %{:.1}",
            r.audio_sent,
            r.audio_received,
            r.audio_played,
            r.audio_concealed,
            r.audio_recovered,
            r.audio_freq_hz.0,
            r.audio_rms.0,
            r.audio_coverage * 100.0
        );
    }
    println!("Bitiş            gönderici: {}, alıcı: {}", r.sender_end, r.receiver_end);
    Ok(())
}
