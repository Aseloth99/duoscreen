//! "Pilde Güç Tasarrufu": when a computer of the session saves power, and how much the picture is held back.
//!
//! A computer saves power (when the user has the setting on) while
//! - it runs on its battery and the battery is below [`LOW_PCT`], or the level cannot be read, or
//! - Windows' own battery saver is on (whatever the level).
//!
//! It stops once it is plugged in, or the battery is back above [`HIGH_PCT`] (and the battery saver is off). Between the
//! two levels it keeps what it did (hysteresis: a battery wavering around 30 % does not flip the picture every minute).
//! While it saves, the picture is held at [`SAVING_FPS`] frames per second and at most [`SAVING_MBPS`] Mbit/s.

/// Under this level (on the battery) the picture is held back ...
pub const LOW_PCT: u8 = 30;
/// ... and above this one it is let go again.
pub const HIGH_PCT: u8 = 40;
/// The frame rate while saving.
pub const SAVING_FPS: u32 = 30;
/// The bitrate cap while saving (Mbit/s): enough for a sharp 1080p30 / 1440p30 desktop.
pub const SAVING_MBPS: u32 = 20;

/// What Windows says about the power (GetSystemPowerStatus).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PowerReading {
    /// Off the charger.
    pub on_battery: bool,
    /// Battery level 0..=100; None = no battery or not known.
    pub percent: Option<u8>,
    /// Windows' battery saver is on.
    pub saver: bool,
}

/// Why a computer saves power.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Reason {
    #[default]
    None,
    /// On its battery and the battery is low (or its level is not known).
    LowBattery,
    /// Windows' battery saver is on.
    Saver,
}

impl Reason {
    /// On the wire (`RemoteStats::power_reason`) and in the status ("" / "low" / "saver").
    pub fn code(self) -> u8 {
        match self {
            Reason::None => 0,
            Reason::LowBattery => 1,
            Reason::Saver => 2,
        }
    }
    pub fn from_code(c: u8) -> Reason {
        match c {
            1 => Reason::LowBattery,
            2 => Reason::Saver,
            _ => Reason::None,
        }
    }
    pub fn word(self) -> &'static str {
        match self {
            Reason::None => "",
            Reason::LowBattery => "low",
            Reason::Saver => "saver",
        }
    }
}

/// The cap a saving computer asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PowerCap {
    pub fps: u32,
    pub mbps: u32,
    pub reason: Reason,
}

/// The decision with its memory (one per computer and session; see the module notes).
#[derive(Debug, Clone, Copy, Default)]
pub struct BatteryPolicy {
    saving: bool,
}

impl BatteryPolicy {
    /// The cap now, from the setting (`enabled`) and a fresh reading; None = full speed.
    pub fn update(&mut self, enabled: bool, r: PowerReading) -> Option<PowerCap> {
        if !enabled {
            self.saving = false;
            return None;
        }
        let low = r.on_battery && r.percent.is_none_or(|p| p < LOW_PCT);
        let recovered = !r.on_battery || r.percent.is_some_and(|p| p > HIGH_PCT);
        if r.saver || low {
            self.saving = true;
        } else if recovered {
            self.saving = false;
        }
        if !self.saving {
            return None;
        }
        let reason = if r.saver { Reason::Saver } else { Reason::LowBattery };
        Some(PowerCap { fps: SAVING_FPS, mbps: SAVING_MBPS, reason })
    }

    pub fn saving(&self) -> bool {
        self.saving
    }
}

/// The cap a sender keeps when its own battery and the receiver's both ask for one: the lower numbers, its own reason
/// first. `remote` comes from the receiver's stats: (fps, mbps, reason); an older receiver only says "saving" (fps 0 =
/// not said: [`SAVING_FPS`], and no bitrate number: the cap is scaled with the frame rate as before).
pub fn combine(local: Option<PowerCap>, remote: Option<PowerCap>) -> Option<(PowerCap, bool)> {
    match (local, remote) {
        (Some(l), Some(r)) => Some((PowerCap { fps: l.fps.min(r.fps), mbps: l.mbps.min(r.mbps), reason: l.reason }, true)),
        (Some(l), None) => Some((l, true)),
        (None, Some(r)) => Some((r, false)),
        (None, None) => None,
    }
}

/// The receiver's cap as its stats say it (`save_power`, `power_fps`, `power_mbps`, `power_reason`). An older
/// receiver says only `save_power`: 30 fps, the bitrate scaled with the frame rate (mbps 0).
pub fn remote_cap(save_power: bool, fps: u32, mbps: u32, reason: u8) -> Option<PowerCap> {
    save_power.then(|| PowerCap {
        fps: if fps > 0 { fps } else { SAVING_FPS },
        mbps,
        reason: match Reason::from_code(reason) {
            Reason::None => Reason::LowBattery,
            r => r,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bat(p: u8) -> PowerReading {
        PowerReading { on_battery: true, percent: Some(p), saver: false }
    }
    fn ac(p: u8) -> PowerReading {
        PowerReading { on_battery: false, percent: Some(p), saver: false }
    }

    #[test]
    fn a_low_battery_saves_and_a_charger_or_a_recovered_level_lets_go() {
        let mut p = BatteryPolicy::default();
        // a full battery: full speed (the old rule held back on any battery)
        assert_eq!(p.update(true, bat(90)), None);
        assert_eq!(p.update(true, bat(31)), None);
        let c = p.update(true, bat(29)).unwrap();
        assert_eq!((c.fps, c.mbps, c.reason), (SAVING_FPS, SAVING_MBPS, Reason::LowBattery));
        // between the two levels it keeps saving (the battery wavers, or charges slowly)
        assert!(p.update(true, bat(35)).is_some());
        assert!(p.update(true, bat(40)).is_some(), "40 is not above 40");
        assert_eq!(p.update(true, bat(41)), None, "above 40: full speed again");
        // ... and from full speed the band does not start saving either
        assert_eq!(p.update(true, bat(35)), None);
        assert!(p.update(true, bat(12)).is_some());
        // the charger: at once, whatever the level
        assert_eq!(p.update(true, ac(12)), None);
        assert_eq!(p.update(true, ac(12)), None);
    }

    #[test]
    fn windows_battery_saver_saves_at_any_level_and_only_while_on() {
        let mut p = BatteryPolicy::default();
        let saver = |on_battery, pct| PowerReading { on_battery, percent: Some(pct), saver: true };
        assert_eq!(p.update(true, saver(true, 80)).map(|c| c.reason), Some(Reason::Saver));
        // plugged in with the saver still on (Windows lets it stay on): still saving
        assert_eq!(p.update(true, saver(false, 80)).map(|c| c.reason), Some(Reason::Saver));
        // saver off: on the charger -> full speed
        assert_eq!(p.update(true, ac(80)), None);
        // saver off on a battery in the band: the saving it was in goes on, now for the low battery's sake
        p.update(true, saver(true, 35));
        assert_eq!(p.update(true, bat(35)).map(|c| c.reason), Some(Reason::LowBattery));
    }

    #[test]
    fn the_setting_off_or_a_desktop_pc_never_saves() {
        let mut p = BatteryPolicy::default();
        assert_eq!(p.update(false, bat(5)), None);
        assert_eq!(p.update(false, PowerReading { saver: true, ..bat(5) }), None);
        assert!(!p.saving());
        // a desktop: no battery, on mains
        assert_eq!(p.update(true, PowerReading { on_battery: false, percent: None, saver: false }), None);
        // on a battery whose level Windows cannot read: it saves (the old rule, nothing better is known)
        assert!(p.update(true, PowerReading { on_battery: true, percent: None, saver: false }).is_some());
        // switched off while saving: full speed at once
        assert_eq!(p.update(false, bat(5)), None);
        assert_eq!(p.update(true, bat(35)), None, "the band remembers nothing from before the setting went off");
    }

    #[test]
    fn caps_of_both_computers_and_of_older_receivers() {
        let l = PowerCap { fps: 30, mbps: 20, reason: Reason::Saver };
        let r = PowerCap { fps: 24, mbps: 25, reason: Reason::LowBattery };
        assert_eq!(combine(Some(l), Some(r)), Some((PowerCap { fps: 24, mbps: 20, reason: Reason::Saver }, true)));
        assert_eq!(combine(None, Some(r)), Some((r, false)));
        assert_eq!(combine(Some(l), None), Some((l, true)));
        assert_eq!(combine(None, None), None);
        // an older receiver says only "saving"
        assert_eq!(remote_cap(true, 0, 0, 0), Some(PowerCap { fps: SAVING_FPS, mbps: 0, reason: Reason::LowBattery }));
        assert_eq!(remote_cap(true, 30, 20, 2), Some(PowerCap { fps: 30, mbps: 20, reason: Reason::Saver }));
        assert_eq!(remote_cap(false, 30, 20, 2), None);
        for r in [Reason::None, Reason::LowBattery, Reason::Saver] {
            assert_eq!(Reason::from_code(r.code()), r);
        }
        assert_eq!((Reason::LowBattery.word(), Reason::Saver.word(), Reason::None.word()), ("low", "saver", ""));
    }
}
